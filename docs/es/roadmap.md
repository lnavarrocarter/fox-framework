# Roadmap y milestones

[Guía](index.md) | [English](../en/roadmap.md)

## Secuencia de entrega

H1 sigue en revisión documental. H2 tiene [implementación experimental](engine.md)
en [#58](https://github.com/lnavarrocarter/fox-framework/issues/58) y contratos
compartidos ejecutables en [#60](https://github.com/lnavarrocarter/fox-framework/issues/60).
H3–H6 y el plan H8–H12 están fusionados en `main`: los adaptadores elegidos
H5/H6, el artefacto móvil, operaciones, datos, modelos y agentes, vectores,
eventos y despliegue. H7 sigue requiriendo evidencia física y aceptación del
propietario.
La [website Fox real](sites.md) sustituye el generador provisional, incluida la API.
La alpha HTTP vino del PR #44. El siguiente hito es `2.0.0-beta.1`
([notas de versión](release-notes.md)), preparada en `main` y con tag solo tras
la aprobación del propietario; no es la versión estable H7.

| Hito | Alcance | Dependencias | Seguimiento |
| --- | --- | --- | --- |
| H1 | Contrato bilingüe, arquitectura, lenguaje, seguridad y migración | Infraestructura Rust #44 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/4), [#45](https://github.com/lnavarrocarter/fox-framework/issues/45) |
| H2 | Parser/evaluador Fox restringido y renderizado estático/dinámico | H1 revisado y fixtures de conformidad | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/5), [#51](https://github.com/lnavarrocarter/fox-framework/issues/51) |
| H3 | Sitio estático real, composición, assets y CLI | H2 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/3), [#52](https://github.com/lnavarrocarter/fox-framework/issues/52) |
| H4 | Integración HTTP dinámica, controles web/API y observabilidad | H2; paralelo a H3 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/1), [#53](https://github.com/lnavarrocarter/fox-framework/issues/53) |
| H5 | Autenticación/autorización y persistencia | H4; primer adaptador elegido por caso real | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/2), [#54](https://github.com/lnavarrocarter/fox-framework/issues/54) |
| H6 | Streaming/WebSockets, agentes/IA y recuperación del ecosistema | H4; tareas concretas de datos pueden requerir H5 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/6), [#55](https://github.com/lnavarrocarter/fox-framework/issues/55); plugins P1 [#137](https://github.com/lnavarrocarter/fox-framework/issues/137) en [plugins](plugin-api.md), P2 [#138](https://github.com/lnavarrocarter/fox-framework/issues/138) (envoltorios de crates, `deploy/app`) en [plugins](plugin-api.md#plugins-para-los-crates-de-integración) |
| H7 | Validación de compatibilidad, seguridad, paquete y primer release estable | H3 y H4; H1/H2 heredados | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/7), [#56](https://github.com/lnavarrocarter/fox-framework/issues/56) |
| H8 | Operación: health/readiness, resiliencia y OpenTelemetry | #92 cerrado; [ADR de adaptadores](adapters.md) | [#104](https://github.com/lnavarrocarter/fox-framework/issues/104) implementado en [salud](health.md); [#105](https://github.com/lnavarrocarter/fox-framework/issues/105) en [resiliencia](resilience.md); [#106](https://github.com/lnavarrocarter/fox-framework/issues/106) en [telemetría](telemetry.md) |
| H9 | Datos: PostgreSQL, MySQL/MariaDB, Redis, MongoDB, DynamoDB | H8 | [#107](https://github.com/lnavarrocarter/fox-framework/issues/107) en [SQL](sql.md), [#108](https://github.com/lnavarrocarter/fox-framework/issues/108) en [Redis](redis.md) (sesiones: [#124](https://github.com/lnavarrocarter/fox-framework/issues/124)), [#109](https://github.com/lnavarrocarter/fox-framework/issues/109) en [bases documentales](documents.md) |
| H10 | IA y agentes: Anthropic, Ollama, GitHub Models, agentes y vectores | H8; pgvector requiere H9 | [#110](https://github.com/lnavarrocarter/fox-framework/issues/110) en [proveedores de modelos](models.md), [#111](https://github.com/lnavarrocarter/fox-framework/issues/111) en [agentes](agents.md), [#112](https://github.com/lnavarrocarter/fox-framework/issues/112) en [almacenes vectoriales](vectors.md) |
| H11 | Eventos y sockets: bus tipado, outbox, salas y pub/sub | H8; Redis de H9 | [#113](https://github.com/lnavarrocarter/fox-framework/issues/113) implementado en [eventos](events.md) (NATS JetStream: [#129](https://github.com/lnavarrocarter/fox-framework/issues/129)); [#114](https://github.com/lnavarrocarter/fox-framework/issues/114) en [salas](rooms.md) |
| H12 | Despliegue: Docker/Compose, Helm, Lambda, systemd y LXC | H8 | [#115](https://github.com/lnavarrocarter/fox-framework/issues/115), [#116](https://github.com/lnavarrocarter/fox-framework/issues/116), [#118](https://github.com/lnavarrocarter/fox-framework/issues/118) en [despliegue](deploy.md); [#117](https://github.com/lnavarrocarter/fox-framework/issues/117) en [AWS Lambda](lambda.md) |
| Beta | `2.0.0-beta.1`: H8–H12 completados; versión, changelog y notas | H8–H12 fusionados | [Notas de versión](release-notes.md); tag `v2.0.0-beta.1` (pre-release, 2026-12-15) |
| H14 | Islas interactivas: interactividad en el navegador hidratada con el motor Fox en WASM | Aceptado; implementación después de [#147](https://github.com/lnavarrocarter/fox-framework/issues/147) | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/14), [#166](https://github.com/lnavarrocarter/fox-framework/issues/166); [ADR de islas](islands.md) (aceptado; sin implementar) |

No convertir todo H5/H6 en prerrequisito del release sin acordar el alcance.
No inventar fechas ni anunciar rendimiento/cobertura antes de medirlos.

## Aceptación de H1

- [#46](https://github.com/lnavarrocarter/fox-framework/issues/46): visión y arquitectura actual/propuesta bilingües.
- [#47](https://github.com/lnavarrocarter/fox-framework/issues/47): contrato `.fox` revisable, separando decisiones de gramática propuesta.
- [#48](https://github.com/lnavarrocarter/fox-framework/issues/48): confianza, seguridad y requisitos de verificación futura.
- [#49](https://github.com/lnavarrocarter/fox-framework/issues/49): matriz de migración honesta e inicio rápido actual.
- [#50](https://github.com/lnavarrocarter/fox-framework/issues/50): navegación equivalente, enlaces locales, sitio estático y CI.

H1 se termina tras revisión y fusión, no solo al escribir documentos o abrir
un PR. La gramática propuesta requiere decisiones explícitas antes de H2.

## Siguientes bloques acotados

El [MVP WASM](wasm.md), seguido en
[#65](https://github.com/lnavarrocarter/fox-framework/issues/65), demuestra
ejecución `.fox` en navegador y paridad con salida nativa. Se comprueba layout
Chromium móvil emulado; sigue pendiente aceptación Android/iOS real.

1. [#62](https://github.com/lnavarrocarter/fox-framework/issues/62): fronteras
   dirigidas de tipos/accesos/HTML/recursos y pruebas independientes de
   coherencia JSON Schema/render implementadas en la rama de trabajo. Ver
   [alcance y exclusiones semánticas](engine.md); siguen requiriendo revisión.
2. [#68](https://github.com/lnavarrocarter/fox-framework/issues/68) añade
   [fuzzing acotado de compilador/render](fuzzing.md), semillas revisadas y
   artefactos de CI. Siguen pendientes campañas largas y revisión de la pila.
   CI verde no completa H1/H2 ni autoriza fusiones automáticas.
3. [#70](https://github.com/lnavarrocarter/fox-framework/issues/70):
   [revisión de consolidación](stack-review.md) de la pila fijada. El propietario
   aprobó composición compartida estática/HTTP/WASM y preparar PR sin fusionar.
   El [contrato H3/H4](sites-web.md) ya está aprobado, incluida la referencia API
   mediante Fox. La verificación técnica #70 está completa; la autoridad para
   revisar/fusionar sigue con el propietario.
4. [Composición compartida](composition.md), [CLI/website](sites.md),
   [HTTP/OpenAPI/observaciones](http-adapters.md) y [controles web](web-controls.md)
   están implementados para revisión. H3 sigue #75/#77/#78; H4 sigue #74/#73/#76.
   Completar requiere CI del head exacto y revisión, no solo código escrito.

La [guía del motor](engine.md) ya documenta formato numérico implementado,
API de helpers, reglas HTML y límites numéricos. Las páginas H1 son referencias
históricas de diseño, no la lista actual de pendientes. Los helpers nativos
son código cooperativo confiable, no ejecución aislada.

## Documentación y publicación

El pipeline Fox real renderiza landing, guías y API pública desde metadata
estructurada del compilador, conservando navegación, rutas y anclas.
Python solo prepara entradas; no requiere HTML rustdoc ni servicio Node.
Ver [build/preview, confinamiento y propiedad de salida](sites.md).
Pages se despliega desde `main`; aún no hay release con tag ni publicado.
Un artefacto de PR no es un release. Chromium desktop/emulado no es aceptación
Android/iOS real; ese criterio previo a publicación permanece abierto.

Al comenzar otros hitos, dividir sus issues generales en tareas acotadas con
dependencias reales y evidencia de aceptación. El plan no fusiona, publica
releases ni cierra automáticamente PRs npm obsoletos.
