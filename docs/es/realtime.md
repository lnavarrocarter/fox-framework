# SSE y WebSockets acotados

[Guía](index.md) | [English](../en/realtime.md)

La feature nativa opt-in `streaming` implementa
[#84](https://github.com/lnavarrocarter/fox-framework/issues/84).
No registra endpoints automáticamente. WASM core-only y la API existente
`Response = http::Response<Full<Bytes>>` permanecen sin cambios.

```sh
cargo run --locked --features streaming --example realtime
curl -N http://127.0.0.1:3000/events
cargo test --locked --features streaming --test streaming
```

El ejemplo escucha en loopback y permite el Origin WebSocket exacto
`http://127.0.0.1:3000`. No equivale a autenticación ni TLS.
Aplicar permisos antes de crear streams/upgrades y configurar política Origin
explícita. Origin ausente se rechaza salvo habilitación explícita de clientes
no navegador. Los headers de proxy no establecen confianza.

## Admisión y presupuestos

`Realtime::new(StreamLimits)` valida configuración finita. Defaults: 64 cuerpos
SSE/sockets upgrade activos, 16 eventos en cola, 64 KiB por evento codificado o
frame/mensaje WebSocket, 8 MiB de datos admitidos, 4096 ítems y duración absoluta
de 60 segundos. La saturación devuelve HTTP 503 inmediatamente.

SSE `send` espera espacio en cola; éxito significa admisión, no entrega.
Los errores de presupuesto son explícitos. Senders clonados comparten totales.
Soltar todos los senders finaliza; `closed()` señala pérdida del cuerpo.
Los campos de evento rechazan inyección newline/NUL y los saltos de datos
siguen normalización event-stream. JSON usa el serializer normal, no
interpolación HTML.

WebSockets usa una implementación de protocolo mantenida con límites de
frames/mensajes. Receive/send cuentan mensajes y controles de aplicación contra
presupuestos compartidos de ambas direcciones; framing y respuestas automáticas
de control no son un medidor de bytes de red. No es techo rígido de heap ni
garantía de ancho de banda. Ping/pong y cierre normal usan el protocolo;
`close()` completa el handshake. Versión no soportada devuelve HTTP 426/versión13.

## Compatibilidad, middleware y cancelación

La respuesta mantiene el tipo público de cuerpo completo. Una extensión privada
de un solo uso lleva el cuerpo futuro al servidor. Middleware normal de status,
headers, CORS, cuotas y autorización sigue aplicándose. El stream real **no**
está en el `Full` vacío: middleware de buffering/compresión debe reconocer
streams, no transformar ese vacío como si fuera el payload.
Usar `streaming::is_event_stream(&response)` para detectar esa extensión.

HEAD suprime el cuerpo sin inventar Content-Length cero y libera capacidad.
SSE debe conservar status200; estado inválido/consumido falla explícitamente.
El transporte elimina Content-Length y Transfer-Encoding del caller para
cuerpos de eventos dinámicos.

Respuestas de eventos usan `Connection: close` explícito: otra solicitud no
omite su plazo de conexión. Un timer independiente cubre flush de socket
bloqueado aunque Hyper deje de consultar el cuerpo. Se retiene capacidad hasta
terminar el transporte, no solo producir el cuerpo. Respuestas completas
ordinarias conservan su keepalive anterior.

La desconexión cierra productores SSE. IO WebSocket expone desconexión/errores;
los callbacks son Rust confiable cooperativo, no sandbox. Duración/apagado
cancelan callbacks y cierran transportes; apagado no promete un último frame
close ni entrega de eventos en cola. Los upgrades participan del ciclo acotado
de tareas/drain del servidor, no quedan como conexiones detached.
Código nativo bloqueante sigue sin poder interrumpirse con seguridad.

Las observaciones conservan semántica H4: finalizar el future de solicitud no
significa finalizar el stream ni entregar bytes. No se agregan etiquetas con
URL cruda, tokens, body ni peer.

Regresiones TCP reales cubren bytes/Unicode SSE, backpressure, límites de ítems
y totales, HEAD, desconexión, duración, apagado y compatibilidad de Response;
WebSocket cubre Origin/key/version, saturación, echo/ping/close y presupuestos.
Safari/iPhone y Chrome/Android reales siguen siendo un
[gate físico separado](mobile-h5-h7.md).
