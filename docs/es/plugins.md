# ADR: sistema de plugins

[Guía](index.md) | [English](../en/plugins.md)

**Estado:** aceptado por el propietario el 2026-12-15 ([#55](https://github.com/lnavarrocarter/fox-framework/issues/55)).
La fase 1 ([#137](https://github.com/lnavarrocarter/fox-framework/issues/137))
está implementada tras la feature `plugins`; ver la [guía de plugins](plugin-api.md),
que también indica dónde la implementación difiere de la API propuesta aquí.
La fase 2 ([#138](https://github.com/lnavarrocarter/fox-framework/issues/138))
está implementada: `fox-otel`, `fox-redis`, `fox-sql` y `fox-events` tienen una
feature `plugin`, y `deploy/app` se construye con plugins (ver
[plugins para los crates de integración](plugin-api.md#plugins-para-los-crates-de-integración)
y las diferencias [más abajo](#crates-existentes-como-plugins)). La fase 3
(plugins como componentes WASM) no está implementada y sigue necesitando su
propia decisión.

## Contexto

El framework TypeScript tenía un sistema de plugins en tiempo de ejecución
(`tsfox/core/plugins`, eliminado en el reemplazo Rust):

- Un plugin era un módulo npm con un manifiesto `plugin.json` (nombre,
  versión, `main`, dependencias, permisos declarados, esquema JSON de
  configuración). El cargador recorría directorios y hacía `require()` del
  archivo de entrada; la recarga en caliente borraba el módulo de la caché de
  `require` de Node.
- `IPlugin` tenía `initialize(context)`, `configure(config)`, `destroy()`,
  `onHook`, `onEvent` y `healthCheck` opcionales, con diez estados de ciclo de
  vida desde `registered` hasta `stopped`/`error`.
- El contexto daba a cada plugin la app completa, un logger, hooks con nombre
  de texto y prioridades (`app:request`…), un bus de eventos y un contenedor de
  servicios (fábricas singleton, transient y scoped buscadas por texto).
- Los permisos (`filesystem`, `network`, `database`, `process`…) se declaraban
  y se comparaban con una lista permitida, pero nada los aplicaba en tiempo de
  ejecución: el "sandbox" solo escribía un mensaje. Un plugin corría con todos
  los derechos del proceso.

Casi todo lo que hacían los plugins TS ya tiene un lugar tipado en Rust: rutas
y middleware (`App::route`, `App::middleware`), comprobaciones de readiness
(`health`), hooks de telemetría (`App::telemetry`, `fox-otel`), eventos
(`fox-events`) y un crate por integración bajo el
[contrato de adaptadores](adapters.md). Falta una forma de empaquetar varios de
esos registros, más el trabajo de arranque y apagado, como una unidad
reutilizable con dependencias y un orden predecible.

## Opciones

| Opción | Cómo funciona | Seguridad y aislamiento | Estabilidad | Coste | Encaje |
| --- | --- | --- | --- | --- | --- |
| **A. Trait `Plugin` en compilación** | Los crates implementan un trait; la app llama a `App::plugin(…)` en `main`. | Mismo proceso y derechos que la app, como cualquier dependencia; se revisa con `Cargo.lock` y `cargo audit`. Sin aparentar un sandbox. | Semver normal del trait; versiones en lockstep con el núcleo. | Sin cargador en ejecución; solo se compilan los crates usados. | Coincide con el ADR de adaptadores: configuración explícita, `validate()`, sin leer el entorno. |
| **B. Bibliotecas dinámicas** (`libloading`, `abi_stable`) | Cargar `.so`/`.dylib` en ejecución. | Código nativo con todos los derechos, cargado desde disco; frontera FFI `unsafe`. | Rust no tiene ABI estable: los plugins deben coincidir con el compilador y la versión exacta del núcleo, o pasar por los tipos restringidos de `abi_stable`. | Cargador, comprobaciones de versión, builds por plataforma, sin `async` a través de la frontera sin pegamento extra. | Malo: rompe las garantías de lockstep y el modelo de confianza. |
| **C. Componentes WebAssembly** (`wasmtime` + WIT) | Plugins compilados a componentes WASM; el host expone interfaces WIT. | Sandbox real: aislamiento de memoria, solo las capacidades que concede el host, límites de fuel y tiempo. | Las interfaces WIT tienen versión y son neutrales al lenguaje. | Dependencia grande (`wasmtime`), copia de cada petición/respuesta en la frontera, arranque en frío más lento. | Bueno para extensiones no confiables o de terceros; coherente con el modelo acotado del motor de plantillas WASM. |

## Decisión

1. **Fases 1–2: opción A.** Añadir una feature `plugins` a `fox-framework` con
   un trait `Plugin` y `App::plugin`. Los plugins son crates normales, de
   confianza como cualquier dependencia. La documentación debe decirlo claro:
   los permisos **no** se aplican, porque nada dentro del proceso puede
   aplicarlos.
2. **Sin carga dinámica (opción B).** Sin ABI estable añadiría código `unsafe`
   y acoplamiento de versiones a cambio de poco frente a recompilar.
3. **Fase 3, opcional: opción C** para extensiones no confiables, como un crate
   aparte `fox-wasm-plugins` con su propia decisión, solo si aparece un caso de
   uso real (por ejemplo, filtros de petición aportados por usuarios). Las
   capacidades se conceden explícitamente a cada plugin.

## API propuesta (fase 1)

```rust
pub trait Plugin: Send + Sync + 'static {
    /// Unique, stable id: lowercase ASCII letters, digits and `-`, ≤ 48 bytes.
    fn name(&self) -> &'static str;

    /// Plugins that must be registered and started before this one.
    fn depends_on(&self) -> &'static [&'static str] {
        &[]
    }

    /// Build time, synchronous: add routes, middleware, health checks,
    /// a telemetry hook and shared services. No I/O here.
    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError>;

    /// After `bind`/`into_dispatcher`, before the first request: connect,
    /// warm caches, spawn background tasks through the given handle.
    fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async { Ok(()) })
    }

    /// During graceful shutdown, within the remaining drain deadline,
    /// in reverse start order.
    fn shutdown<'a>(&'a self, ctx: &'a ShutdownContext) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

let app = App::create(config)?
    .plugin(FoxOtelPlugin::new(otel_config)?)?
    .plugin(RedisPlugin::new(redis_config)?)?
    .plugin(EventsPlugin::new(bus_config).depends_on_redis())?;
```

**Ciclo de vida.** *Configurar* es el constructor del plugin: una struct de
configuración explícita con `validate()`, como todo adaptador; Fox nunca pasa
a un plugin un mapa de configuración genérico ni el entorno. *Registrar* se
ejecuta al llamar a `App::plugin`, en orden de dependencias. *Arrancar* se
ejecuta una vez enlazado el servidor, en secuencia y en orden topológico, cada
uno con un timeout; un fallo aborta el arranque y llama a `shutdown` de los
plugins ya arrancados. *Apagar* se ejecuta al empezar el drenaje, en orden
inverso, compartiendo el plazo de apagado del servidor.

**Orden.** Nombres duplicados, dependencias desconocidas y ciclos son errores
de configuración al registrar, nunca en ejecución. El orden de registro
desempata.

**Qué puede tocar un plugin,** a través de `PluginRegistrar`: añadir rutas (los
conflictos son errores, como hoy), añadir middleware, añadir health checks,
fijar el hook de telemetría (solo un plugin puede hacerlo) e insertar
servicios compartidos tipados. **Qué no puede tocar:** rutas o middleware de
otros plugins, la configuración del servidor (dirección, límites, timeouts),
los ajustes de confianza del motor de plantillas, ni los servicios de otro
plugin salvo por tipo a través del registro público.

**Servicios compartidos.** Un registro tipado reemplaza el contenedor por
texto de TS: `registrar.provide(Arc<T>)` en construcción,
`request.service::<T>()` en handlers y `ctx.service::<T>()` en `start`. Un valor
por tipo; proporcionar un tipo dos veces es un error. No hay fábricas scoped ni
transient: el estado por petición vive en el handler y el estado de la app es
un `Arc`.

**Hooks y eventos.** Los hooks por texto de TS pasan a ser puntos de extensión
tipados que ya existen (middleware para `app:request`, telemetría para los spans
de petición, health para el estado). Los eventos de aplicación van por
`fox-events`; no hay un segundo bus de eventos en el núcleo.

## Crates existentes como plugins

Cada crate mantiene su API actual y añade un envoltorio fino `…Plugin` detrás
de una feature `plugin`, así las apps que no usan plugins no pagan nada:

| Crate | El plugin registra | Arranque / apagado |
| --- | --- | --- |
| `fox-otel` | hook de telemetría, ruta `/metrics` opcional | vaciar y cerrar exportadores |
| `fox-redis` | health check, cliente `Redis` como servicio | conectar; cerrar el pool |
| `fox-sql` | health check, `Database` como servicio | conectar; cerrar el pool |
| `fox-mongo`, `fox-dynamodb` | health check, cliente como servicio | conectar; cerrar |
| `fox-events` | `EventBus` como servicio; depende de `fox-redis`/`fox-sql` si se usan brokers o el outbox | arrancar relays y consumidores; drenar colas |
| crates de modelos y vectores | cliente como servicio, health check del proveedor | ninguno |
| `fox-lambda` | no es plugin: es un transporte (`Dispatcher`), no una función de la app | — |

**Tal como se implementó en la fase 2.** Los cuatro crates requeridos siguen
la tabla, salvo:

- El cliente de Redis y el pool SQL se abren en `start`, después de
  `register`, así que se proporcionan como `plugins::Started<Redis>` y
  `Started<Database<D>>` (fijados una vez en `start`). `EventBus` y `FoxOtel` se
  proporcionan tal cual.
- `SqlPlugin` nunca migra: un arranque que supera su plazo se descarta, y una
  migración descartada a medias puede dejar un esquema aplicado a medias
  (MySQL y MariaDB no deshacen el DDL). Las apps llaman a
  `fox_sql::plugin::migrate` antes de `bind` o como un job único: espera la
  conexión y luego corre hasta el final. Se descartó una tarea separada (un
  arranque fallido termina el proceso y la cancela igual) y también un
  presupuesto de arranque declarado (una estimación que solo mueve la
  cancelación).
- `OtelPlugin::new` recibe el `FoxOtel` ya construido: la app instala antes su
  capa de `tracing`, porque Fox no tiene un subscriber global.
- `EventsPlugin` deduce `depends_on` de lo que ejecuta (`relay_outbox` añade
  `sql`, `consume_redis_stream` añade `redis`) y suscribe los handlers
  declarados en `start`.
- `fox-mongo`, `fox-dynamodb`, los crates de modelos y vectores y NATS aún no
  tienen envoltorio; nada en su diseño lo impide.

## Migración desde los plugins TS

| TypeScript | Rust |
| --- | --- |
| manifiesto `plugin.json` | `Cargo.toml` del crate del plugin; versión en lockstep |
| `initialize(context)` | `register` (construcción) + `start` (E/S asíncrona) |
| `configure(config)` | struct de configuración tipada del plugin y `validate()` |
| `destroy()` | `shutdown` |
| `hooks.register('app:request', …)` | `registrar.middleware(…)` |
| `events.on(…)` | suscripciones de `fox-events` |
| `services.singleton('name', …)` | `registrar.provide(Arc<T>)` |
| `healthCheck()` | `registrar.health_check(…)` |
| permisos declarados, "sandbox" | ninguno en la fase 1 (documentado como código de confianza); capacidades WIT en la fase 3 |
| recorrido de directorios, recarga en caliente | no soportado: los plugins se compilan dentro; reiniciar para cambiarlos |

## Plan de implementación

Seguimiento bajo #55: P1 en [#137](https://github.com/lnavarrocarter/fox-framework/issues/137), P2 en [#138](https://github.com/lnavarrocarter/fox-framework/issues/138); P3 requiere su propia decisión.

1. **P1: trait `Plugin` y registro en el núcleo** (feature `plugins`).
   Aceptación: `Plugin`, `PluginRegistrar`, `StartContext`,
   `ShutdownContext`, `PluginError`; `App::plugin`; orden topológico con
   errores para duplicados, dependencias desconocidas y ciclos; registro de
   servicios tipado con `Request::service` y `StartContext::service`; timeouts
   de arranque y vuelta atrás; apagado en orden inverso dentro del plazo de
   drenaje, también a través de `Dispatcher`; tests unitarios de cada caso de
   error y de orden; guía EN/ES.
2. **P2: envoltorios de plugin para los crates existentes.** Aceptación:
   feature `plugin` en `fox-otel`, `fox-redis`, `fox-sql`, `fox-events` (el
   resto opcional) con tests que los arrancan y paran en una app real (los
   jobs de integración reutilizan los contenedores de servicio existentes);
   `deploy/app` reescrita con plugins como ejemplo de referencia; matriz de
   migración actualizada. **Hecho** en #138.
3. **P3 (opcional, decisión aparte): plugins como componentes WASM.**
   Aceptación: un crate `fox-wasm-plugins` con un mundo WIT versionado para
   filtros de petición, concesión explícita de capacidades, límites de fuel y
   memoria, y tests de que un plugin no alcanza el sistema de archivos, la red
   ni el entorno sin concesión; revisión de dependencias de `wasmtime` antes de
   fusionar.

## Consecuencias

- Los plugins son tan seguros como cualquier otra dependencia, no más; la
  documentación lo dice en vez de prometer un sandbox que el proceso no puede
  dar.
- Sin carga en ejecución ni recarga en caliente, una pérdida deliberada frente
  a TS.
- Las integraciones pasan a ser una línea en `main` con un orden de arranque y
  parada garantizado, que hoy cada app escribe a mano.
