# Arquitectura

[Guía](index.md) | [English](../en/architecture.md)

## Arquitectura HTTP disponible

```text
TcpListener -> Hyper HTTP/1.1 -> límites de cuerpo/plazo -> router Fox
            -> middleware async -> handler -> respuesta HTTP completa
```

`FoxFactory` crea instancias independientes de `App`. `App::bind` devuelve un
`Server` realmente enlazado, que acepta conexiones y espera su finalización.
Los closures capturan el estado; no existe singleton global. `Next` es una
continuación de middleware de un solo uso. Ver [código actual](../../src/lib.rs).

El router clasifica solo entre rutas del método pedido: un literal de otro
método no oculta un parámetro coincidente (`GET /users/new` llega a
`GET /users/:id` aunque exista `POST /users/new`). `HEAD` recurre a `GET`, y
solo si ningún método coincide se responde 405 con `Allow` de todas las rutas
de esa ruta.

Un pánico en un handler produce un 500 que cierra la conexión, sin filtrar el
mensaje. Un pánico en una tarea de conexión o callback upgrade se registra sin
detener el servidor; el primero se devuelve tras el drenado. Los errores de
`accept` no detienen el servidor: los de un cliente se ignoran y el agotamiento
de descriptores/buffers espera 100 ms antes de reintentar. `write_timeout`
(30 s por defecto) cierra conexiones cuya escritura queda bloqueada porque el
cliente dejó de leer; el progreso reinicia el plazo.

Por defecto el servidor almacena cuerpos/respuestas completos. La feature nativa
opcional `streaming` agrega SSE/WebSockets conservando Response público.
HTTP/2 y TLS siguen fuera del servidor. H2 mantiene compilación/renderizado
de plantillas como módulo portable separado.

## Arquitectura experimental del motor

```text
fuente .fox -> parser -> AST de documento/expresiones -> validación semántica
            -> evaluación pura acotada + helpers registrados
            -> renderer consciente del contexto -> HTML
```

El parser debe separar declaraciones de HTML, conservar ubicaciones e
identificar contextos de interpolación. La validación debe detectar inputs
faltantes, sintaxis no soportada, helpers desconocidos y ciclos antes de generar
resultado. Ni sustituciones por regex ni un runtime JavaScript definen el lenguaje.

El mismo evaluador/renderer debe servir ambos modos desde H2:

| Modo | Origen del contexto | Resultado |
| --- | --- | --- |
| Estático | Datos explícitos de build | HTML para el generador de sitios de H3 |
| Dinámico | Datos explícitos por render | HTML para la integración HTTP de H4 |

Obtener datos, autenticar y consultar bases corresponde a la aplicación,
fuera de la evaluación pura de plantillas. Los helpers reciben valores
explícitos y deben cumplir su contrato revisado de capacidades y recursos.

## Separación de responsabilidades

H2 comprende parsing, evaluación, renderizado y diagnósticos. H3 comprende
descubrimiento del sitio, assets, rutas, aislamiento de salida y CLI build/preview.
H4 comprende integración HTTP y controles web/API. El [módulo del motor](engine.md)
implementa la primera entrega vertical H2; H3/H4 están implementados y fusionados.

Un diseño futuro puede cachear documentos parseados inmutables. Los contextos
por solicitud nunca deben filtrarse entre renders; cachear respuestas es otra
funcionalidad. H1 no fija crates, firmas de traits ni ABI de helpers.

## Decisiones de adaptadores H5/H6 elegidos

El [contrato elegido por el propietario](mobile-h5-h7.md) mantiene `auth`,
`streaming` y `ai` nativos y opt-in. El motor puro y WASM core-only no adquieren
sus capacidades de base de datos, red ni identidad.

El [primer adaptador auth](auth.md) usa usuarios Argon2id locales, sesiones
opacas hasheadas, roles/ownership SQLite transaccionales y Origin/CSRF exactos.
El editor renderiza plantillas Fox confiables; obtener credenciales/permisos
permanece fuera de evaluación.

[Tiempo real](realtime.md) usa extensión privada de transporte de un solo uso,
canales acotados y librería de protocolo WebSocket. El servidor sigue los
callbacks upgrade en el mismo conjunto de tareas de apagado, no como conexiones
background sin propietario. Middleware que transforma cuerpos debe reconocer
respuestas streaming.

El [cliente IA](ai.md) obtiene JSON no confiable de endpoint/modelo explícitos
y aplica el esquema/validador existentes. No ejecuta plantillas, scripts ni
herramientas generadas. Clientes HTTP y selección de modelos no se vuelven
globals del motor.

Son adaptadores nuevos reducidos, no ports compatibles de todos los paquetes
1.x. Reportes móviles físicos y revisión H7 siguen siendo gates separados.

Ver [lenguaje](fox-language.md) y [seguridad](security.md).
