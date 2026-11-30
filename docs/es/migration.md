# Migración y compatibilidad

[Guía](index.md) | [English](../en/migration.md)

## Reemplazo actual

`2.0.0-alpha.1` es un reemplazo Rust reducido, no un port con paridad ni un
binding Node. Los releases npm existentes no cambian. El árbol completo 1.x
se conserva en `fd888a62bd762a986094cfb9b9ca9a216034a3c0`.

El [PR #44](https://github.com/lnavarrocarter/fox-framework/pull/44) introduce
Rust y sigue siendo prerrequisito mientras no esté fusionado. Documentar no
lo fusiona, publica un crate ni cierra actualizaciones npm históricas.

## Matriz de capacidades

| Capacidad | Disponible en la alpha | Dirección futura |
| --- | --- | --- |
| Factory independiente, configuración, router HTTP/1.1 | Sí | Endurecimiento/integración H4 |
| Middleware async, JSON/errores tipados, límites y apagado HTTP | Sí | Controles web/API H4 |
| CLI para proyectos HTTP Rust | Sí | Build/preview de sitios `.fox` H3 |
| Parser `.fox`, funciones/helpers, renderizado HTML | No | Motor estático y dinámico H2 |
| Layouts, componentes, assets y generación de sitios | No | Composición revisada H2; flujo de sitios H3 |
| Validación, CORS, rate limiting, OpenAPI | Sin capacidades dedicadas | H4 |
| Logging | Middleware tracing opcional | Observabilidad ampliada H4 |
| Autenticación/autorización, adaptadores de datos | No | H5, recuperación progresiva |
| Streaming/WebSockets, agentes/IA, caché/eventos/plugins | No | H6, contratos separados |
| TLS y HTTP/2 | No | No se prometen en estos hitos |
| Sitio Next.js/Nextra | Retirado | Documentación estática bilingüe y rustdoc |

Los ocho adaptadores de datos, seis de autenticación, paquetes de modelos,
vectores, telemetría y serverless, plantillas, caché, eventos y plugins/resiliencia
siguen sin portarse. Un elemento del roadmap no demuestra implementación.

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

La alpha Rust no puede renderizar un archivo `.fox` antiguo. H2 debe clasificar
cada ejemplo como soportado, transformado explícitamente o rechazado.
Los cuerpos JavaScript `Exec::` no se traducen ni ejecutan automáticamente.
Los valores calculados `Input::` siguen la dirección aprobada de funciones
restringidas; la [sintaxis del borrador](fox-language.md) aún requiere revisión.

Renderizado estático y dinámico deben compartir ese contrato desde el primer
motor. La integración HTTP y comandos de sitios llegan mediante H4/H3.

## Releases y mantenimiento

La alpha no está publicada en crates.io; usar dependencias locales para el CLI.
Los PRs npm históricos quedan obsoletos al fusionar el reemplazo, no al escribir
esta documentación. No modificar Projects ajenos al alcance sin autorización.
No se prometen rendimiento, cobertura ni preparación para producción.
H7 define el primer release estable sin exigir paridad total del ecosistema.
