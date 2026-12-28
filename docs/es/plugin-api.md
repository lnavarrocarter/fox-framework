# Plugins: trait y registro en el núcleo

[Guía](index.md) | [English](../en/plugin-api.md)

La feature opt-in `plugins` implementa la fase 1 del
[ADR de plugins](plugins.md) ([#137](https://github.com/lnavarrocarter/fox-framework/issues/137)).
Un plugin empaqueta rutas, middleware, health checks, un hook de telemetría y
servicios tipados como una unidad, con un arranque y un apagado ordenados. La
fase 2 ([#138](https://github.com/lnavarrocarter/fox-framework/issues/138))
añade plugins para `fox-otel`, `fox-redis`, `fox-sql` y `fox-events`; ver
[más abajo](#plugins-para-los-crates-de-integración).

**Modelo de confianza.** Un plugin es una dependencia Rust normal, compilada
dentro de la app. Corre en el mismo proceso con los mismos permisos y nada
limita lo que hace su código: no hay manifiesto, lista de permisos, sandbox ni
carga en tiempo de ejecución. Revisa los crates de plugins como cualquier otra
dependencia (`Cargo.lock`, `cargo audit`).

```rust,ignore
use fox_framework::plugins::{BoxFuture, Plugin, PluginError, PluginRegistrar, StartContext};
use fox_framework::{Method, text};
use std::sync::Arc;

pub struct Counter(std::sync::atomic::AtomicU64);

pub struct CounterPlugin;

impl Plugin for CounterPlugin {
    fn name(&self) -> &'static str {
        "counter"
    }

    fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        app.provide(Arc::new(Counter(Default::default())))?
            .route(Method::POST, "/hits", |request| async move {
                let counter = request.service::<Counter>()?;
                let hits = counter.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                Ok(text(hits.to_string()))
            })?;
        Ok(())
    }

    fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            ctx.service::<Counter>()?;
            Ok(())
        })
    }
}

let server = FoxFactory::create(config)?
    .plugin(CounterPlugin)?
    .bind()
    .await?;
server.serve_until(fox_framework::shutdown_signal()).await?;
```

```sh
cargo test --locked --features plugins --test plugins
```

## Ciclo de vida

| Paso | Cuándo | Qué se ejecuta |
| --- | --- | --- |
| Configurar | El constructor del plugin | Una config tipada con `validate()`. Fox nunca pasa a los plugins un mapa de config ni el entorno. |
| Registrar | `App::plugin(…)` | Comprobación de nombre, versión, timeout de arranque y dependencias; luego `Plugin::register` en el acto. |
| Arrancar | `App::bind`, con el listener ya enlazado; o `Dispatcher::start` | `Plugin::start` en orden de registro, de uno en uno, cada uno dentro de `Plugin::start_timeout` (30 s por defecto). |
| Apagar | `Server::serve_until`, tras drenar las conexiones; o `Dispatcher::shutdown` | `Plugin::shutdown` en orden inverso, dentro de lo que quede de `ServerConfig::shutdown_timeout`, pero al menos `Plugin::shutdown_floor` (cero por defecto, como mucho 60 s). |

Si un arranque falla, excede su timeout o entra en pánico, los plugins ya
arrancados se apagan en orden inverso (dentro de `shutdown_timeout`) y se
devuelve el error: `bind` falla con un `io::Error` que envuelve el
`PluginError`, y el listener se cierra. El arranque ocurre una vez por app; una
segunda llamada falla con `AlreadyStarted`.

`shutdown` solo se llama en los plugins que arrancaron. Se llama a todos,
aunque uno anterior haya agotado el plazo. Un apagado que devuelve un error, o
que sigue en curso al llegar su plazo (y se cancela), se informa en
`ShutdownIncomplete`, con el primer error como `source`; `serve_until`
devuelve entonces `Other` (un error) o `TimedOut`. Un mínimo deja correr un
flush final cuando el drenaje agotó el plazo, así el apagado puede terminar
después como mucho la suma de los mínimos. Los plugins se apagan después de
drenar las conexiones, así las peticiones en curso pueden seguir usando sus
servicios.

Si se cancela el futuro de `bind` mientras arrancan los plugins, o un `Server`
se descarta, o se cancela su futuro `serve_until`, mientras los plugins están
en marcha, se lanza en el runtime de Tokio actual un apagado
acotado de mejor esfuerzo (dentro de `shutdown_timeout`) y se registra un
aviso. No puede ejecutarse si el propio runtime se está cerrando, así que
espera a `serve_until`.

Un apagado pedido mientras los plugins aún arrancan cancela el plugin que se
está arrancando, apaga los ya arrancados antes de su plazo y hace fallar el
arranque con `StartCancelled`. Un apagado antes de arrancar cierra la app, así
que un arranque posterior falla con `AlreadyStarted`. Un apagado también hace
que un rollback u otro apagado en curso terminen antes de su plazo, y vuelve
dentro de ese plazo, informando en `ShutdownIncomplete` los plugins que aún se
estén apagando. Si un futuro de arranque o de apagado se descarta a medias, la
app rechaza peticiones y el siguiente apagado reintenta los plugins que quedaron
en marcha o a medio apagar. El apagado solo informa éxito cuando ya no queda
ningún plugin en marcha; un pánico en `start` o
`shutdown`, incluso antes de que exista el futuro del plugin, se captura como
cualquier otro fallo.

## Orden y errores de registro

Las dependencias de un plugin (`Plugin::depends_on`) deben estar registradas
cuando se pasa a `App::plugin`. Por eso el orden de registro siempre es un
orden válido de dependencias, y es el orden de arranque. Cada comprobación
falla en el acto, con un `PluginError` que nombra el plugin:

| `PluginErrorKind` | Causa |
| --- | --- |
| `InvalidName` | No son de 1 a 48 bytes de letras ASCII minúsculas, dígitos y `-`. |
| `InvalidVersion` | No son de 1 a 64 caracteres ASCII imprimibles sin espacios. |
| `InvalidStartTimeout` | Cero, o demasiado grande para el reloj. |
| `InvalidShutdownFloor` | Más de 60 s. |
| `DuplicatePlugin` | Otro plugin tiene el mismo nombre. |
| `UnknownDependency` | Una dependencia aún no está registrada; regístrala antes. |
| `DependencyCycle` | El plugin depende de sí mismo. No se pueden construir ciclos más largos: un lado siempre es una dependencia desconocida. |
| `Route` | Una ruta no es válida o choca con otra existente. |
| `Config` | El nombre de un health check no es válido o ya existe. |
| `TelemetryConflict` | Otro plugin ya instaló el hook de telemetría. |
| `DuplicateService` | Ya se proporcionó un servicio del mismo tipo. |
| `Failed` | Error propio del plugin (`PluginError::new`). |

En ejecución: `MissingService` (ningún plugin proporcionó ese tipo),
`NotStarted` (un `Started<T>` leído antes de que su plugin lo fijara),
`AlreadyStarted`, `StartTimeout`, `StartPanicked`, `StartCancelled` y
`ShutdownIncomplete`.

## Qué puede registrar un plugin

Con `PluginRegistrar`: `route` (como `App::route`), `middleware` (se añade a
la cadena global, después del middleware añadido antes del plugin),
`health_check` (con la feature `health`), `telemetry` (un plugin como máximo)
y `provide`. `App::telemetry` de la propia aplicación siempre gana, se llame
antes o después de registrar el plugin; el campo `telemetry` del snapshot
indica si el hook del plugin es el instalado.
Un plugin no puede ver ni cambiar la config del servidor, las rutas ni el
middleware de otros plugins, ni el motor de plantillas.

**Servicios.** `provide(Arc<T>)` comparte un valor por tipo. Los handlers lo
leen con `request.service::<T>()` y los plugins en `start` con
`ctx.service::<T>()`. Ambos devuelven `Result<Arc<T>, PluginError>`; con `?`
en un handler, un servicio ausente se convierte en un `500` registrado en el
log. No hay fábricas scoped ni transient: el estado por petición se queda en el
handler.

**Valores abiertos en `start`.** `register` no hace E/S, así que un plugin
que abre una conexión proporciona un `Started<T>` vacío y lo fija una vez en
`start`; los handlers leen `request.service::<Started<T>>()?.get()?`. Antes de
fijarlo, `get` falla con `NotStarted` (las peticiones solo se atienden cuando
todos los plugins están en marcha); un segundo `set` falla con
`AlreadyStarted`.

## Plugins para los crates de integración

La fase 2 ([#138](https://github.com/lnavarrocarter/fox-framework/issues/138))
añade una feature `plugin`, con un módulo `plugin`, a cuatro crates. Cada
constructor comprueba una config tipada y devuelve el tipo de error del crate;
`register` no hace E/S; nada de la config (URLs, contraseñas, cabeceras de
exportación) llega al snapshot. Las demás APIs de los crates no cambian.

| Crate | Plugin (nombre) | Proporciona | `start` / `shutdown` | `depends_on` |
| --- | --- | --- | --- | --- |
| `fox-otel` | `OtelPlugin` (`otel`) | `FoxOtel`; el hook de telemetría, ruta de Prometheus opcional | nada / vacía y detiene los exportadores | ninguna |
| `fox-sql` | `SqlPlugin<D>` (`sql`) | `Started<Database<D>>`, check de readiness | conecta (reintentando) o un pool perezoso / cierra; nunca migra | ninguna |
| `fox-redis` | `RedisPlugin` (`redis`) | `Started<Redis>`, check de readiness | conecta (reintentando) / cierra | ninguna |
| `fox-events` | `EventsPlugin` (`events`) | `EventBus`; `Started<Outbox<D>>` con el relay | suscribe, arranca relay y consumidores / los detiene, drena el bus | `sql` con `relay_outbox`, `redis` con `consume_redis_stream` |

Registra `otel` primero para que se detenga el último.
[`deploy/app`](../../deploy/app/src/lib.rs) es la app de referencia; las guías
de [telemetría](telemetry.md#como-plugin), [SQL](sql.md#como-plugin),
[Redis](redis.md#como-plugin) y [eventos](events.md#como-plugin) describen cada
config.

## Transportes sin servidor

`Dispatcher` (que usa `fox-lambda`) no tiene listener que enlazar, así que
arranca y apaga los plugins de forma explícita. Con plugins registrados, cada
petición recibe `503` hasta que `Dispatcher::start` tiene éxito, y de nuevo
tras `Dispatcher::shutdown`. Una app sin plugins no necesita ninguna de las
dos llamadas. `start_until` (un plazo de arranque y otro de rollback) y `shutdown_until`
reciben plazos explícitos para transportes que acotan el arranque o el apagado; `fox-lambda` los usa (ver
[AWS Lambda](lambda.md#plugins)).

```rust,ignore
let dispatcher = app.into_dispatcher();
dispatcher.start().await?;
// … dispatch requests …
dispatcher.shutdown().await?;
```

## Inspeccionar plugins

`App::plugins()`, `Server::plugins()` y `Dispatcher::plugins()` devuelven un
`PluginSnapshot`: cada plugin en orden de registro, su estado del ciclo de vida
(`registered`, `starting`, `running`, `stopping`, `stopped`, `failed`) y lo que
registró. Se construye solo con nombres, versiones, patrones de ruta, nombres
de health checks y nombres de tipos Rust, nunca con valores de config, así que
no contiene secretos. `fox inspect --json`
([#144](https://github.com/lnavarrocarter/fox-framework/issues/144))
imprimirá esta forma.

```json
{
  "format_version": 1,
  "plugins": [
    {
      "name": "counter",
      "version": "1.0.0",
      "depends_on": [],
      "state": "running",
      "start_timeout_ms": 30000,
      "registered": {
        "routes": [{ "method": "POST", "path": "/hits" }],
        "middleware": 0,
        "health_checks": [],
        "services": ["my_app::Counter"],
        "telemetry": false
      }
    }
  ]
}
```

`format_version` solo cambia cuando se elimina un campo o cambia su
significado; dentro de una versión pueden aparecer campos nuevos. Los nombres
de tipo de los servicios vienen de `std::any::type_name` y solo sirven para
diagnóstico.

## Diferencias con el ADR

- `Plugin::version` es obligatorio, para que el snapshot pueda informarlo, y
  `Plugin::start_timeout` (30 s por defecto) fija el plazo de arranque de cada
  plugin, como `HealthCheck::timeout`.
- Como el registro se ejecuta dentro de `App::plugin`, las dependencias deben
  registrarse antes que quienes dependen de ellas; solo la dependencia de sí
  mismo se informa como ciclo.
- El apagado empieza después de drenar las conexiones, no a la vez, para que
  las peticiones en curso conserven sus servicios; comparte el mismo plazo.
- `Dispatcher` gana `start`, `start_until`, `shutdown`, `shutdown_until`,
  `has_plugins` y `plugins`, y responde `503` mientras los plugins no están en
  marcha. `fox-lambda` arranca los plugins durante el init y los apaga con
  `SIGTERM`.
- La fase 2 añade `Started<T>` y `PluginErrorKind::NotStarted` para los valores
  que un plugin abre en `start`; `provide(Arc<T>)` del ADR no basta, porque
  `register` no hace E/S. `shutdown` devuelve `Result`. El [ADR](plugins.md#crates-existentes-como-plugins)
  lista en qué difieren los envoltorios de crates de su tabla.
