# Migración y compatibilidad

[Guía](index.md) | [English](../en/migration.md)

## Reemplazo actual

`2.0.0-beta.1` es un reemplazo Rust, no un port con paridad ni un binding
Node. Desde la alpha recupera la mayoría de las integraciones 1.x como crates
separados (bases de datos, Redis, proveedores de modelos, agentes, vectores,
eventos, despliegue); ver las [notas de versión](release-notes.md). Los
releases npm existentes no cambian. El árbol completo 1.x se conserva en
`fd888a62bd762a986094cfb9b9ca9a216034a3c0`.

El [PR #44](https://github.com/lnavarrocarter/fox-framework/pull/44) introdujo
Rust y está fusionado. Documentar no publica un crate ni cierra
actualizaciones npm históricas.

## Matriz de capacidades

| Capacidad | Disponible en la beta | Dirección futura |
| --- | --- | --- |
| Factory independiente, configuración, router HTTP/1.1 | Sí | Endurecimiento/integración H4 |
| Middleware async, JSON/errores tipados, límites y apagado HTTP | Sí | Controles web/API H4 |
| CLI para proyectos HTTP/sitios Rust | Sí | [Build/preview confinado](sites.md) |
| Parser `.fox`, funciones/helpers, renderizado HTML | Experimental (H2) | [Subconjunto implementado](engine.md), no H2 completo |
| Coherencia esquema exportado / render | Pruebas H2 dirigidas con validación draft 2020-12 independiente | [Fronteras estructurales y exclusiones semánticas](engine.md) |
| Fuzzing del motor | [Smoke nativo acotado](fuzzing.md), tooling nightly aislado | Campañas largas y targets más amplios pendientes; sin certificación |
| Layouts, componentes, assets y generación de sitios | Implementado (H3) | [Composición](composition.md), [sitios](sites.md) |
| Validación HTTP, CORS, rate limiting, OpenAPI | H4 implementado, opt-in | [Adaptadores](http-adapters.md), [controles](web-controls.md) |
| Logging, trazas y métricas | Span `http.request` con convenciones OTel y contexto W3C; crate `fox-otel` exporta trazas, métricas RED y logs por OTLP/HTTP y Prometheus opcional | [Telemetría](telemetry.md), [alcance y privacidad](http-adapters.md) |
| Autenticación/autorización, adaptadores de datos | `auth` opcional: sesiones/roles locales y SQLite | [Editor con permisos](auth.md); otros adaptadores diferidos |
| Streaming/WebSockets | `streaming` opcional: transportes nativos acotados, salas con presencia y backplane enchufable (Redis en `fox-redis`) | [Contrato de wire/duración](realtime.md), [salas](rooms.md) |
| Health checks y readiness | `health` opcional: `/healthz`, `/readyz`, checks acotados y drenaje | [Salud](health.md), [resiliencia](resilience.md), [telemetría](telemetry.md) |
| Generación de datos IA | `ai` opcional: endpoint/modelo compatible explícitos | [Datos validados, no ejecución de fuentes generadas](ai.md) |
| Resiliencia (reintentos, circuit breaker, bulkheads) | `resilience` opcional: políticas componibles sin servidor | [Políticas y eventos](resilience.md); adaptadores H9–H11 |
| PostgreSQL, MySQL/MariaDB | Crate `fox-sql`: pool, transacciones, migraciones explícitas, health check | [Guía SQL](sql.md); `auth` sobre PostgreSQL pendiente |
| Redis: caché, rate limiting distribuido, pub/sub | Crate `fox-redis`: caché JSON con TTL, `QuotaStore` compartido para el limitador del núcleo, pub/sub acotado | [Redis](redis.md); sesiones de `auth` en Redis en [#124](https://github.com/lnavarrocarter/fox-framework/issues/124) |
| Bases documentales (MongoDB, DynamoDB) | Crates `fox-mongo` y `fox-dynamodb`: repositorios tipados con versión y paginación | [Bases documentales](documents.md) |
| Almacenes vectoriales (pgvector, Qdrant, Chroma, Pinecone) | Contrato `fox-vectors` con filtros portables y almacén en memoria; crates `fox-qdrant`, `fox-chroma`, `fox-pinecone` y la feature `pgvector` de `fox-sql` | [Almacenes vectoriales](vectors.md) |
| Modelos de chat (Anthropic, Ollama, GitHub Models/Copilot, compatibles con OpenAI) | Contrato opcional `models`/`ai` más los crates `fox-anthropic`, `fox-ollama`, `fox-github-models`: herramientas, streaming, errores tipados | [Proveedores de modelos](models.md) |
| Agentes con herramientas | Crate `fox-agents`: bucle acotado con herramientas validadas, hook de aprobación y límites | [Agentes](agents.md) |
| Eventos (bus, outbox, brokers) | Crate `fox-events`: bus tipado con reintentos y dead letters, outbox transaccional sobre `fox-sql`, Redis Streams, NATS JetStream | [Eventos](events.md) (NATS: [#129](https://github.com/lnavarrocarter/fox-framework/issues/129)) |
| Despliegue (Docker, Compose, Kubernetes/Helm, systemd, LXC) | Plantillas en `deploy/` que ejecutan un servicio de ejemplo construido con plugins; `shutdown_signal()` drena con SIGTERM | [Despliegue](deploy.md) |
| Serverless (AWS Lambda) | Crate `fox-lambda`: APIs REST y HTTP de API Gateway y Function URLs por el pipeline normal, plantilla SAM | [AWS Lambda](lambda.md) |
| Plugins | Opcional `plugins`: trait `Plugin`, arranque/apagado ordenados, servicios tipados y un snapshot inspeccionable; una feature `plugin` en `fox-otel`, `fox-redis`, `fox-sql` y `fox-events` ([#138](https://github.com/lnavarrocarter/fox-framework/issues/138)), usada por `deploy/app`. Sin carga en tiempo de ejecución, manifiestos ni permisos (TS `tsfox/core/plugins`) | [Plugins](plugin-api.md), [ADR](plugins.md); sin envoltorio `fox-mongo`, `fox-dynamodb`, los crates de modelos y vectores y NATS |
| TLS y HTTP/2 | No | No se prometen en estos hitos |
| Sitio Next.js/Nextra | Retirado; guías/API bilingües renderizadas con Fox | [Build y publicación](sites.md) |

Los primeros adaptadores nuevos de identidad local/SQLite y modelo compatible
no prometen compatibilidad de API histórica. Los restantes adaptadores de
datos/identidad/proveedor/serverless siguen sin portarse, y los plugins se
compilan dentro en vez de cargarse en tiempo de ejecución;
la resiliencia tiene sus políticas base (`resilience`), Redis su crate
`fox-redis`, los almacenes vectoriales los crates `fox-vectors` y los
eventos el crate `fox-events`, no la API heredada. El roadmap no demuestra implementación.

## Migrar aplicaciones HTTP

Usar `FoxFactory`, `App`, `ServerConfig` y `Server` públicos e independientes.
Enlazar antes de anunciar disponibilidad; `local_addr` devuelve el puerto
asignado por el sistema. No hay singleton, callback anticipado ni prefijo
`/api` automático. Importan rutas exactas, mayúsculas y slash final.
Esperar `serve_until` para finalizar las conexiones.

Los límites por defecto son 1 MiB de cuerpo, 30 segundos para headers y otros
30 para cuerpo/handler, 1.024 conexiones aceptadas concurrentes y 10 segundos
para apagado. Los handlers async deben cooperar; no se interrumpe código
bloqueante. Los errores internos se sanitizan. Headers opcionales no equivalen
a autenticación, CSRF ni TLS.

Ver el [inicio rápido disponible](getting-started.md).

## Límite de migración del `.fox` histórico

El renderer histórico sustituía `{{name}}` y `{{object.member}}`. Otros helpers
trataban `Input::`, `$name`, secciones y acciones; el ejemplo histórico mezclaba
esas formas. Eso no demuestra que hubiera un lenguaje completo integrado.

No asumir compatibilidad de archivos `.fox` antiguos. H2 rechaza el alias de
interpolación y directivas ejecutables históricas; clasificar cada ejemplo
como soportado, transformado explícitamente o rechazado.
Los cuerpos JavaScript `Exec::` no se traducen ni ejecutan automáticamente.
Los valores calculados `Input::` siguen la dirección aprobada de funciones
restringidas; ver el [subconjunto implementado](engine.md), no solo el borrador H1.

Renderizado estático y dinámico deben compartir ese contrato desde el primer
motor. Los adaptadores HTTP y comandos de sitios están implementados en H4/H3.

## Releases y mantenimiento

La beta no está publicada en crates.io; usar dependencias Git o locales.
Los PRs npm históricos quedan obsoletos al fusionar el reemplazo, no al escribir
esta documentación. No modificar Projects ajenos al alcance sin autorización.
No se prometen rendimiento, cobertura ni preparación para producción.
H7 define el primer release estable sin exigir paridad total del ecosistema.
