# Documentación de Fox

[Inicio](home.md) | [English](../en/index.md)

Fox evoluciona hacia un framework Rust centrado en documentos web `.fox`, con
compilación estática y renderizado dinámico.
La versión `2.0.0-beta.1` (preparada, aún sin tag) añade operaciones, datos,
modelos y agentes, vectores, eventos y despliegue como crates separados; ver
las [notas de versión](release-notes.md). El [motor](engine.md) sigue siendo
experimental, sin afirmación de versión estable.

## Comienza aquí

- [Notas de versión: 2.0.0-beta.1](release-notes.md)
- [Inicio rápido: disponible hoy](getting-started.md)
- [Ejemplos ejecutables y build de la website](examples.md)
- [Motor experimental y creación con IA](engine.md)
- [Composición tipada compartida](composition.md)
- [Sitios Fox reales, CLI y website](sites.md)
- [Render HTTP tipado y OpenAPI](http-adapters.md)
- [Snapshots estáticos, CORS y cuotas acotadas](web-controls.md)
- [Identidad SQLite, sesiones y editor con permisos](auth.md)
- [SSE y WebSockets acotados](realtime.md)
- [Salas, difusión y presencia sobre sockets](rooms.md)
- [Salud: liveness y readiness](health.md)
- [Plugins: trait y registro en el núcleo](plugin-api.md)
- [Inspect: la app como estructura (`fox inspect --json`)](inspect.md)
- [MCP: herramientas de Fox para agentes de código (`fox mcp`)](mcp.md)
- [Generadores: rutas, plugins y adapters (`fox gen`)](generators.md)
- [Generación configurable de datos IA tipados](ai.md)
- [Proveedores de modelos: Anthropic, Ollama, GitHub Models y compatibles con OpenAI](models.md)
- [Agentes: bucles de herramientas acotados sobre cualquier modelo](agents.md)
- [Documentación legible por modelos: llms.txt y AGENTS.md](llms.md)
- [Diagnósticos: códigos estables y `fox check`](diagnostics.md)
- [Políticas de resiliencia: timeouts, reintentos, circuit breaker y bulkheads](resilience.md)
- [Telemetría: convenciones de tracing y OpenTelemetry](telemetry.md)
- [Bases de datos SQL: PostgreSQL y MySQL/MariaDB](sql.md)
- [Redis: caché, rate limiting compartido y pub/sub](redis.md)
- [Bases documentales: MongoDB y DynamoDB](documents.md)
- [Almacenes vectoriales: pgvector, Qdrant, Chroma y Pinecone](vectors.md)
- [Eventos: bus tipado, outbox transaccional y brokers](events.md)
- [Despliegue: Docker, Compose, Kubernetes, systemd y LXC](deploy.md)
- [AWS Lambda: API Gateway y Function URLs](lambda.md)
- [Artefacto de aceptación iPhone/Android real](mobile-acceptance.md)
- [Render real en navegador: MVP WebAssembly y límites móviles](wasm.md)
- [Fuzzing acotado del motor y reproducción](fuzzing.md)
- [Revisión de consolidación de la pila H1/H2](stack-review.md)

La guía del motor describe comportamiento implementado y conformidad ejecutable.
Leerla antes de las referencias históricas de diseño siguientes.

## Diseño y referencia

- [Visión: Fox para personas y modelos](vision.md)
- [Kit de prensa: textos, anuncios y marca](press-kit.md)
- [Arquitectura: actual y propuesta](architecture.md)
- [Contrato aprobado de implementación H3/H4](sites-web.md)
- [Contrato móvil y H5-H7 elegido por el propietario](mobile-h5-h7.md)
- [Política de soporte y gates de evidencia H7](release-readiness.md)
- [Lenguaje Fox: especificación propuesta](fox-language.md)
- [Contrato aprobado de tipos](types.md)
- [Contrato aprobado de expresiones y dependencias](expressions.md)
- [Contrato aprobado de helpers Rust](helpers.md)
- [Política aprobada de recursos](resources.md)
- [Modelo de seguridad y requisitos de implementación](security.md)
- [Migración y compatibilidad](migration.md)
- [Roadmap y milestones de GitHub](roadmap.md)
- [ADR: estructura de crates de adaptadores (H8–H12)](adapters.md)
- [ADR (aceptado, fase 1 implementada): sistema de plugins](plugins.md)
- [ADR (aceptado, sin implementar): islas interactivas hidratadas con WASM](islands.md)

## Estados de lectura

**Disponible** significa implementado en la beta Rust. **Dirección aprobada**
significa una decisión de diseño aprobada, no una función implementada.
**Propuesto** identifica detalles de un borrador que deben revisarse antes de
implementarlos. **Planificado** identifica trabajo futuro, no terminado.

Las páginas H1 conservan ejemplos históricos de diseño; la [guía del motor](engine.md)
identifica el subconjunto implementado. Hay ejemplos ejecutables de
[HTTP](../../examples/hello.rs) y [plantillas](../../examples/marketing.rs).
Las comprobaciones automáticas verifican archivos equivalentes y enlaces
locales, no la calidad de traducción ni la implementación de sintaxis propuesta.

Seguimiento: [H1 #45](https://github.com/lnavarrocarter/fox-framework/issues/45).
