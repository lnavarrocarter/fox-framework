# Datos tipados de IA

[English](../en/ai.md) | [Alcance H5–H7](mobile-h5-h7.md)

La característica nativa opcional `ai` proporciona `fox_framework::ai::DataClient`.
Habilita el adaptador HTTP, no IA dentro del motor puro ni del WASM solo-core.
Es el adaptador reducido de #85, no un port de agentes históricos, bases
vectoriales, catálogos de modelos ni ejecución autónoma de herramientas.

## Configuración explícita

Construye un `Arc<Engine>` confiable con el registro raíz cerrado que utilizan
tus componentes Fox registrados. Pásalo a `DataClient::new` junto con `Config`.
`Config::new(endpoint, model)` empieza con HTTPS únicamente, sin credencial y
con límites finitos predeterminados; puedes configurar sus campos como abajo:

```rust,no_run
# #[cfg(feature = "ai")]
# fn example(engine: std::sync::Arc<fox_framework::template::Engine>)
#     -> Result<(), fox_framework::ai::ConfigError> {
use fox_framework::ai::{Config, DataClient, EndpointPolicy, Limits};

let client = DataClient::new(Config {
    // Configuración de la aplicación: endpoint completo de chat-completions,
    // no URL base. Este ejemplo no contacta a ningún proveedor.
    endpoint: "https://provider.invalid/custom/chat/completions".into(),
    model: "your-explicit-model".into(),
    api_key: None, // Proporciona un secreto explícito solo si el proveedor lo exige.
    endpoint_policy: EndpointPolicy::HttpsOnly,
    limits: Limits::default(),
}, engine)?;
# let _ = client;
# Ok(())
# }
```

Clona el cliente inmutable en los handlers; los clones comparten conexiones y
capacidad. `client.generate(prompt).await` devuelve un `serde_json::Value`
completamente validado. Renderízalo por separado con plantillas/componentes Fox
compilados y confiables. Las cadenas que parezcan HTML siguen siendo datos y
deben recibir el escape contextual normal del renderer. Ni este adaptador ni la
validación de tipos JSON garantizan veracidad, autorización o URLs seguras.

No hay proveedor/modelo predeterminado, búsqueda de credenciales en variables
de entorno, descubrimiento de modelos, credenciales alternativas, reintentos,
reparación, descubrimiento de proxies ni seguimiento de redirecciones. HTTPS
verifica certificados normalmente. `EndpointPolicy::LoopbackHttp` permite,
explícitamente, HTTP adicionalmente hacia direcciones IPv4/IPv6 loopback
literales; nunca nombres DNS (incluido `localhost`) ni direcciones LAN.
El tráfico HTTP de desarrollo, incluida cualquier credencial, viaja sin cifrar.
Se rechazan URLs con userinfo, query o fragmento. El endpoint es configuración
confiable del operador, no un destino arbitrario del usuario; HTTPS por sí
solo no impide acceder desde el servidor a redes privadas.

## Contrato de red y campos opcionales

El adaptador envía un POST de chat-completions: `model` explícito, `n: 1`,
`stream: false`, `response_format: {"type":"json_object"}`, un mensaje de sistema
con `Engine::data_schema()` y un mensaje de usuario con el prompt.
**No** solicita un dialecto estricto de esquema específico del proveedor:
muchos exigen todos los campos, lo que contradice las propiedades omitibles
pero no anulables de Fox. El proveedor debe admitir modo objeto JSON y el
envoltorio convencional de respuesta chat-completions; si no, falla sin
degradación silenciosa.

Solo se acepta una elección del asistente con `finish_reason: "stop"` y
contenido de cadena. Se rechazan negativas, llamadas a herramientas/funciones,
truncamiento, múltiples elecciones, cercas markdown y JSON malformado. Un campo
`refusal`, `tool_calls` o `function_call` que sea `null`, vacío (`[]`, `{}`) o
una cadena vacía cuenta como ausente, porque servidores compatibles con OpenAI
como vLLM lo envían así.
El JSON final debe pasar `Engine::validate_data`, incluidos registros cerrados
y semántica opcional/anulable, antes de devolverse. El adaptador nunca ejecuta
helpers del motor, renderiza una plantilla ficticia, compila `.fox` generado,
ejecuta scripts ni invoca herramientas. No hay resultados parciales por streaming.

## Límites, cancelación y errores

Valores predeterminados de `Limits`: prompt de 16 KiB, esquema de 64 KiB,
solicitud serializada de 512 KiB, respuesta completa de 1 MiB, plazo cooperativo
total de 30 segundos y cuatro generaciones concurrentes compartidas.
Cada límite de bytes debe estar entre 1 byte y 16 MiB; el plazo debe ser positivo
y de hasta 300 segundos; la concurrencia entre 1 y 1.024.
Son techos, no reservas ni límites de tokens del proveedor. El proveedor aún
puede cobrar trabajo realizado antes de la cancelación.

Los prompts se cuentan en bytes UTF-8. La escritura serializada del
esquema/solicitud está acotada. Las respuestas se leen incrementalmente y
se comprueban los bytes reales incluso sin `Content-Length` o con transferencia
chunked. También cuenta el envoltorio; nunca se almacena una respuesta sin
límite antes de comprobar su tamaño. No se leen cuerpos no-2xx. No hay cola de
capacidad: el exceso devuelve `Error::Saturated` inmediatamente. Descartar el
future de generación descarta el future de solicitud/cuerpo upstream y libera
su permiso; no hay tareas separadas. La exportación síncrona del esquema, el
procesamiento JSON acotado y la validación del motor no son interrumpibles:
no es un plazo de CPU de tiempo real ni un sandbox.

`ConfigError` y `Error` no conservan texto del proveedor, prompt, credenciales,
errores de transporte, URLs ni datos de validación. El debug de
`Config`/`DataClient` oculta la configuración del proveedor y los headers bearer
se marcan sensibles. No se registra ningún log. `Error::Upstream` solo conserva
el estado; `Error::status()` recomienda estado local del handler (503 capacidad,
413 límites de solicitud, 504 plazo, 502 los demás). No registres tus propios
prompts, datos devueltos, campos crudos de configuración ni secretos.

## Validación determinista

`cargo test --locked --features ai --test ai` prueba proveedores HTTP locales
en puertos loopback efímeros: solicitud/esquema, campos opcionales, rechazo de
tipos/registros abiertos, respuestas malformadas/grandes/chunked, plazo,
saturación, cancelación, desconexión/recuperación, política de endpoint y
rechazo de redirecciones. No requiere proveedor real, API key ni proveedor
o modelo fijo.
