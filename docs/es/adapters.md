# ADR: estructura de crates de adaptadores

[Guía](index.md) | [English](../en/adapters.md)

**Estado:** dirección aprobada para H8–H12 ([#103](https://github.com/lnavarrocarter/fox-framework/issues/103)).
Describe cómo se empaquetan las integraciones de operación, datos, IA, eventos
y despliegue. No describe funciones implementadas.

## Contexto

El framework TypeScript publicaba un paquete por integración (`packages/db-postgres`,
`packages/model-anthropic`…). La versión Rust concentra hoy todo en el crate
`fox-framework` con features (`server`, `site`, `auth`, `streaming`, `ai`). Los
hitos H8–H12 añaden decenas de integraciones con dependencias pesadas
(drivers SQL, SDK de AWS, OpenTelemetry, clientes vectoriales). Meterlas como
features del crate principal alargaría la compilación, mezclaría políticas de
TLS y versiones y haría el CI de cada cambio más lento.

## Decisión

1. **Contratos en el núcleo, implementaciones en crates.** `fox-framework` define
   los traits y tipos compartidos detrás de features ligeras sin dependencias
   externas nuevas:
   - `health`: `HealthCheck`, registro y estado agregado (H8-A).
   - `resilience`: políticas de timeout, reintento, circuit breaker y
     concurrencia sobre `tokio` (H8-B).
   - Convenciones de `tracing` (nombres de spans y atributos) que todo adaptador
     sigue; el exportador OpenTelemetry vive fuera (H8-C).
   - Traits de datos, modelos, vectores y eventos cuando su hito llegue
     (H9–H11).
2. **Un crate por integración con dependencias propias**, en `crates/`:

   | Hito | Crates |
   | --- | --- |
   | H8 | `fox-otel` |
   | H9 | `fox-sql` (features `postgres`, `mysql`), `fox-redis`, `fox-mongo`, `fox-dynamodb` |
   | H10 | `fox-anthropic`, `fox-ollama`, `fox-github-models`, `fox-agents`, `fox-qdrant`, `fox-chroma`, `fox-pinecone`; pgvector como feature `pgvector` de `fox-sql` |
   | H11 | `fox-events` (bus en proceso + outbox), brokers como features (`redis`, `nats`) |
   | H12 | `fox-lambda`; Docker, Helm, systemd y LXC son plantillas en `deploy/`, no crates |

3. **Lo existente se queda donde está para la beta.** `auth` (SQLite) y `ai`
   (endpoint compatible OpenAI) siguen como features del núcleo. Moverlos a
   crates propios se decide después de la beta, con aviso de migración.
4. **Versionado en bloque.** Todos los crates comparten versión con
   `fox-framework` (`[workspace.package]`) y se publican juntos. Dependen del
   núcleo con `path` + `version` exacta.
5. **Mismas reglas para todos los crates:** edition 2024, MSRV igual que el
   núcleo, `rustls` como única pila TLS, runtime `tokio`, sin features por
   defecto que abran red o lean variables de entorno implícitamente.

## Contrato común de un adaptador

Todo crate de adaptador debe:

- Recibir configuración explícita (struct con límites acotados y `validate()`);
  nada de leer el entorno por su cuenta.
- Registrar un `HealthCheck` con timeout propio y sin filtrar detalles internos.
- Envolver las llamadas salientes con las políticas de `resilience`;
  reintentar solo operaciones declaradas idempotentes.
- Emitir spans y métricas con las convenciones de `tracing` del núcleo, sin
  datos personales ni secretos y sin etiquetas de alta cardinalidad.
- Ocultar secretos en `Debug` y en los errores, y mapear sus errores a las
  categorías de error del núcleo.
- Respetar el apagado ordenado del servidor (cerrar pools y conexiones).

## Pruebas y CI

- **Tests unitarios** sin red en cada crate; corren en el job `validate`.
- **Tests de integración** contra el servicio real (Postgres, MySQL, Redis,
  MongoDB, Ollama…) en un job de CI por crate con *service containers*. Se
  activan con `FOX_IT_<SERVICIO>=1`, así que en local no hacen nada sin el
  servicio.
- Los proveedores de pago (Anthropic, Pinecone, DynamoDB real) se prueban con
  dobles HTTP en CI; las pruebas contra el servicio real son manuales y opcionales.
- `cargo audit` cubre todo el workspace.

## Publicación

Ningún crate se publica en crates.io antes de la beta. Publicar es una acción
de release y necesita aprobación explícita del propietario.

## Consecuencias

- Una app solo compila lo que usa: `fox-framework` + los crates que añada.
- Cada integración tiene su propio CI y puede avanzar sin bloquear las demás.
- El workspace crece; el coste de mantenimiento se acota con el contrato común
  y el versionado en bloque.
