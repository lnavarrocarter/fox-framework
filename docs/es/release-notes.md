# Notas de versión: 2.0.0-beta.1

[Guía](index.md) | [English](../en/release-notes.md)

**Estado:** tag `v2.0.0-beta.1` publicado como pre-release de GitHub el
2026-12-15; no se publica nada en crates.io.

La beta completa el plan H8–H12 que siguió a la alpha: operaciones, datos,
modelos y agentes, vectores, eventos y sockets, y despliegue. Cada integración
es su propio crate y sigue el [contrato de adaptadores](adapters.md). Está
completa para ese plan. No es una versión estable ni afirma estar lista para
producción, ni rendimiento ni SLA. La lista completa de cambios está en el
[changelog](../../CHANGELOG.md).

## Instalación

Los crates no están en crates.io. Usa el tag de Git `v2.0.0-beta.1`, con el
mismo origen para todos los crates de Fox, para que sus versiones exactas
coincidan:

```toml
[dependencies]
fox-framework = { git = "https://github.com/lnavarrocarter/fox-framework", tag = "v2.0.0-beta.1", features = ["health", "resilience"] }
fox-sql = { git = "https://github.com/lnavarrocarter/fox-framework", tag = "v2.0.0-beta.1" }
```

## Qué incluye la beta

| Área | Feature del núcleo o crate | Guía |
| --- | --- | --- |
| Salud y readiness | `health` | [Salud](health.md) |
| Resiliencia | `resilience` | [Resiliencia](resilience.md) |
| Telemetría | módulo `telemetry`, `fox-otel` | [Telemetría](telemetry.md) |
| SQL | `fox-sql` (PostgreSQL, MySQL/MariaDB, `pgvector`) | [SQL](sql.md) |
| Redis | `fox-redis` | [Redis](redis.md) |
| Almacenes de documentos | `fox-mongo`, `fox-dynamodb` | [Almacenes de documentos](documents.md) |
| Modelos de chat | `models`, `ai`, `fox-anthropic`, `fox-ollama`, `fox-github-models` | [Proveedores de modelos](models.md) |
| Agentes | `fox-agents` | [Agentes](agents.md) |
| Almacenes vectoriales | `fox-vectors`, `fox-qdrant`, `fox-chroma`, `fox-pinecone` | [Almacenes vectoriales](vectors.md) |
| Eventos | `fox-events` | [Eventos](events.md) |
| Salas de sockets | `streaming` | [Salas](rooms.md) |
| Despliegue | plantillas `deploy/`, `shutdown_signal()` | [Despliegue](deploy.md) |
| AWS Lambda | `fox-lambda` | [AWS Lambda](lambda.md) |

## Actualizar desde 2.0.0-alpha.1

- Sube todos los crates de Fox a la vez; se exigen la versión exacta entre sí.
- Los literales de `ServerConfig` y `AuthLimits` necesitan los campos nuevos
  `write_timeout` y `pending_challenges`, o `..Default::default()`.
- Los `match` sobre `ai::ConfigError` necesitan un brazo para la variante
  nueva `Header`.
- Con `POST /users/:id` registrado, `POST /users/new` ahora llega a ese
  handler en vez de responder 405.
- La feature `ai` también activa `models`, `resilience` y `health`.
- Las plantillas con `href`/`src` dinámicos fuera de los elementos permitidos,
  `<base>`, `<embed>`, `<object>`, `<link rel>` sin revisar o contenido
  interactivo anidado ya no compilan.
- Sustituye un apagado que solo escucha Ctrl-C por
  `fox_framework::shutdown_signal()`, para que `SIGTERM` drene las conexiones
  en contenedores y servicios.

## Límites conocidos

- Sin implementar en esta beta: NATS para eventos
  ([#129](https://github.com/lnavarrocarter/fox-framework/issues/129); en `main` después de la beta, ver
  [eventos](events.md#nats-jetstream)) y sesiones de autenticación en Redis
  ([#124](https://github.com/lnavarrocarter/fox-framework/issues/124)).
- `fox-lambda` acumula las respuestas: sin streaming de respuestas de Lambda,
  eventos ALB ni APIs WebSocket de API Gateway.
- Las salas entre instancias entregan como máximo una vez; los eventos, al
  menos una vez, así que los handlers deben ser idempotentes.
- La receta LXC no se ha ejecutado en un Proxmox real; la compilación arm64
  de Lambda y `sam validate` no forman parte del CI.
- TLS y HTTP/2 corresponden a un reverse proxy. La aceptación en iPhone y
  Android reales (H7) sigue pendiente.
