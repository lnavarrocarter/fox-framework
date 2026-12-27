# Adaptadores HTTP tipados y render

[Guía](index.md) | [English](../en/http-adapters.md)

APIs server implementadas y opt-in de H3/H4.
Rutas ordinarias, `Request::json` y `server` por defecto conservan compatibilidad.
No se invoca implícitamente ningún proveedor de IA, datos, autenticación o despliegue.

## Integración ejecutable

```sh
cargo run --locked --example web_api
```

```sh
curl http://127.0.0.1:3000/
curl -H 'Content-Type: application/json' -d '{"title":"Hello"}' http://127.0.0.1:3000/pages/42
curl http://127.0.0.1:3000/openapi.json
```

El [código](../../examples/web_api.rs) compila un bundle inmutable al arrancar,
registra JSON tipado, monta OpenAPI explícitamente y activa observaciones de
transporte acotadas. Ctrl-C drena el servidor. No necesita proveedor IA/red.

## HTML completo sin bloquear el executor async

`render::HttpRenderer::new(Arc<CompiledBundle>, concurrency)` valida un número
positivo y finito de permisos. Un handler host obtiene datos/bindings y llama
`renderer.render(data, bindings).await`. Datos, secretos, I/O y modelos
permanecen fuera de la evaluación.

Render usa `spawn_blocking`; la saturación devuelve JSON `render_busy` con 503.
No hay cola de espera. Al descartar/cancelar por deadline el futuro, se cancela
el token cooperativo; el worker real conserva su permiso hasta terminar.
Un helper nativo no puede interrumpirse forzosamente. Así, los reintentos tras
timeouts no crean renders aún activos sin límite.

Solo retorna una respuesta UTF-8 `text/html` completa. Fallos son 500 sanitizados,
nunca HTML parcial ni diagnósticos privados de módulos/valores.
Un fallo no contamina solicitudes posteriores. Las pruebas bloquean
deliberadamente un helper más allá del timeout HTTP para verificar retención
del permiso, respuesta async y recuperación.

## Un sistema de tipos para JSON y esquemas

`api::Operation::new(id, method, path, request_engine, response_engine)` describe
una ruta explícita. Los tipos raíz registrados validan entrada/salida mediante
`Engine::validate_data`; no se compila/renderiza una plantilla para validar.
`Engine::data_schema` exporta esas mismas definiciones.

`JsonApi::route` registra un handler async que recibe `(Request, Value)` y
retorna `Result<Value, HttpError>`. Sin motor de entrada no se permite cuerpo.
Los parámetros siguen disponibles mediante `Request::param`.

| Resultado | HTTP |
| --- | --- |
| JSON malformado o cuerpo inesperado | 400 |
| Media JSON no soportada | 415 |
| Tipo cerrado inválido, campos desconocidos o requeridos ausentes | 422 |
| Salida del handler viola el tipo registrado | 500 sanitizado |
| JSON válido | 2xx configurado, 200 por defecto |

JSON admite `application/json` y subtipos válidos `application/*+json`.
Ausencia opcional no es null; no hay coerción. Los errores contienen códigos
estables, no valores enviados. `Request::json` conserva sus errores 400.
Las reglas de negocio siguen siendo código host. No se puede seleccionar
204/205 para estas respuestas JSON; usar rutas ordinarias sin cuerpo/no JSON.

## OpenAPI 3.1 explícito

`JsonApi::document(title, version)` es determinista y no publica ninguna URL.
`JsonApi::mount(app)` monta operaciones y rechaza conflictos.
El documento se publica con una ruta ordinaria explícita, como en el ejemplo,
o con `JsonApi::mount_with_openapi(app, path, title, version)`, que monta las
operaciones y sirve el documento en `GET path`; [`fox inspect`](inspect.md)
informa entonces esa ruta.
Las rutas no registradas no se anuncian.

Se rechazan IDs duplicados, métodos/status no soportados, rutas ambiguas y
nombres de parámetros inconsistentes entre operaciones.
El documento usa rutas `{name}`, parámetros string requeridos, namespaces
únicos de componentes enlazados, tipos registrados y formatos de errores
de transporte/controles declarados. No infiere reglas de negocio/seguridad.

```sh
curl --fail --silent --show-error https://spec.openapis.org/oas/3.1/schema/2022-10-07 --output target/openapi-3.1-schema.json
cargo run --locked --example web_api -- --check-openapi target/openapi-3.1-schema.json
```

Usa el esquema oficial independiente de metadata OpenAPI y el validador
`jsonschema` existente; los esquemas enlazados se comparan aparte con validación
en ejecución y casos TCP HTTP reales. El esquema oficial no valida por sí
solo toda la semántica de los esquemas de aplicación embebidos.

## Observaciones de transporte y orden de controles

`observe::Observability::new(capacity)` retiene 0..=4096 finalizaciones recientes.
Se conecta mediante `app.observability(observer.clone())`; `snapshot()` obtiene
contadores finitos y `take_events()` vacía el ring acotado.
No instala exportador ni endpoint de métricas/OpenAPI automáticamente.

Cada request con headers completos recibe `X-Request-ID` generado por el proceso,
también disponible con `Request::request_id`. No se confía en IDs entrantes.
`Request::route_pattern` y eventos usan el patrón registrado; rutas no
encontradas comparten `unmatched` y métodos desconocidos `OTHER`.
No hay etiquetas de rutas crudas/query/cuerpos/auth/peers ni contadores crecientes.

Las observaciones rodean lectura del cuerpo y deadline del handler, incluidos
errores previos al middleware, 413, 400, 408, respuestas y futuros descartados.
Errores de parseo/headers anteriores al request incrementan un contador separado;
el rechazo por techo de conexiones tiene su propio contador acotado.
Finalización mide el futuro, **no garantiza entrega al cliente**.
Los snapshots concurrentes son aproximados; los IDs no son autenticación.
Los logs explícitos existentes de handlers/conexiones son independientes.

Orden explícito: observación de transporte, limitador opt-in de peer, CORS,
validación tipada y handler. Registrar el limitador antes de CORS para contar
preflights y requests de aplicación rechazados/inválidos. Los errores previos
al middleware son controles de transporte, no cuotas.
Ver [CORS, manifiestos estáticos y cuotas](web-controls.md).

Estas APIs o pruebas verdes no implican fusión, release, aceptación móvil real
ni preparación para producción.
