# AWS Lambda: API Gateway y Function URLs

[Guía](index.md) | [English](../en/lambda.md)

**Estado:** disponible en el crate `fox-lambda`. Seguimiento en
[#117](https://github.com/lnavarrocarter/fox-framework/issues/117) (H12-C);
sigue el [ADR de adaptadores](adapters.md). El repositorio no despliega nada:
la plantilla es para tu propia cuenta de AWS.

`fox-lambda` ejecuta una `App` de Fox normal como función Lambda. Las mismas
rutas, middleware y endpoints de salud responden eventos HTTP de:

| Origen | Payload | `EventKind` |
| --- | --- | --- |
| API REST de API Gateway (integración proxy de Lambda) | 1.0 | `RestApi` |
| API HTTP de API Gateway | 2.0 | `HttpApi` |
| API HTTP de API Gateway | 1.0 | `HttpApiV1` |
| Function URL de Lambda | 2.0 | `FunctionUrl` |

Los demás eventos (ALB, SQS, programaciones, APIs WebSocket) son errores de
la función (`LambdaError::UnsupportedEvent`), así aparecen en las métricas de
errores de Lambda en vez de responderse como HTTP.

```rust,no_run
use fox_framework::{FoxFactory, Method, ServerConfig, health::HealthConfig, text};
use fox_lambda::{FoxLambda, LambdaConfig};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = ServerConfig {
        request_timeout: Duration::from_secs(25),
        ..ServerConfig::default()
    };
    let app = FoxFactory::create(config)?
        .route(Method::GET, "/hello", |_| async { Ok(text("hello")) })?
        .health_endpoints(HealthConfig::default())?;
    FoxLambda::new(app, LambdaConfig::default())?.run().await?;
    Ok(())
}
```

```sh
cargo test --locked -p fox-lambda
```

## Cómo se atiende una petición

La app se construye una vez por entorno de ejecución, antes del primer
evento, y se convierte en un `fox_framework::Dispatcher`. Cada evento pasa
después por el mismo pipeline que en el servidor propio de Fox:

- el span `http.request` y el hook de telemetría instalado (por ejemplo
  `fox_otel`), más un span interno `fox.lambda` solo con el tipo de evento y
  el código de estado: sin ruta, query, cabeceras, cuerpo ni IP;
- observabilidad y `x-request-id`, si están activos;
- el middleware global, también para 404 y 405;
- `ServerConfig::max_body_bytes` (413) y un plazo (408): lo que llegue antes
  entre `request_timeout` y el plazo de la invocación menos
  `LambdaConfig::deadline_margin`, así siempre se envía una respuesta antes de
  que Lambda detenga la función; los pánicos son 500;
- `HEAD` respondido como `GET`, con la longitud pero sin cuerpo.

`ServerConfig::listen_addr`, `write_timeout`, `shutdown_timeout` y
`max_connections` no aplican: Lambda entrega un evento a la vez por entorno y
es dueña de las conexiones.

## Correspondencia

**Método y ruta.** Las APIs REST dan la ruta sin el stage. Las APIs HTTP
llamadas en su dominio `execute-api` mantienen un stage con nombre en la ruta
(`/prod/users`, en ambas versiones del payload); `strip_stage` (activo por
defecto) lo quita para que las rutas nunca lo mencionen. Los dominios propios
apuntan a un stage sin ponerlo en la ruta, así que allí una ruta como
`/prod/status` se enruta tal cual; los stages `$default` y las Function URLs
no tienen stage. Con un dominio propio, configura `base_path` con el mapeo
(`/api`) y se quita antes de enrutar; solo coinciden segmentos completos, así
que `/apiusers` queda igual.

Las rutas del payload 1.0 llegan decodificadas, así que se vuelven a codificar
con porcentajes antes de enrutar, `%` incluido: un `/files/a%41` decodificado
llega a la ruta como `a%41`, no `aA`. El `rawPath` del payload 2.0 conserva
los escapes `%XX` válidos del cliente; solo se escapan los caracteres que una
URI no admite (espacios, no ASCII, un `%` suelto). Los parámetros de ruta
llegan decodificados como siempre.

**Query.** Las APIs HTTP y las Function URLs pasan `rawQueryString` sin
cambios. Las APIs REST solo entregan valores decodificados, así que la query
se reconstruye desde `multiValueQueryStringParameters`: se conservan todos los
valores de una clave repetida, las claves salen ordenadas y los valores se
codifican con porcentajes.

**Cabeceras y cookies.** El payload 1.0 usa `multiValueHeaders`, así que las
cabeceras repetidas siguen separadas. Como en el servidor propio, se aceptan
valores no ASCII y solo se rechazan los caracteres de control. El payload 2.0 une las cabeceras
repetidas con comas y mueve las cookies a `cookies`; se vuelven a unir en una
sola cabecera `cookie`.

**Dirección del cliente.** `Request::peer_addr` es la IP del cliente que
informa API Gateway o la Function URL (`sourceIp`), con puerto 0, o `0.0.0.0`
si falta.

**Cuerpos.** Los cuerpos de petición en base64 se decodifican. Un evento HTTP
mal formado (método, cabecera o base64 inválidos) recibe una respuesta 400.

**Respuestas.** El estado, las cabeceras y el cuerpo se devuelven en el
formato del evento: `multiValueHeaders` para el payload 1.0; en el payload 2.0,
cabeceras unidas con `, ` y cada `Set-Cookie` en `cookies`. Las cabeceras
hop-by-hop (`connection`, `transfer-encoding`, …) se descartan. Los cuerpos
van como texto cuando no hay `Content-Encoding`, el tipo de medio es textual
(`text/*`, JSON, XML, formularios, SVG, o ninguno) y los bytes son UTF-8; todo
lo demás va en base64. Las APIs REST solo entregan respuestas binarias si la
API declara tipos binarios (`*/*`); las APIs HTTP y las Function URLs no
necesitan nada.

## Límites

| Ajuste | Por defecto | Efecto |
| --- | --- | --- |
| `LambdaConfig::strip_stage` | `true` | Quita de la ruta un stage con nombre de la API HTTP |
| `LambdaConfig::base_path` | ninguno | Prefijo que se quita antes de enrutar |
| `LambdaConfig::max_response_bytes` | 6 MiB | Respuestas serializadas mayores pasan a `500 response too large` |
| `LambdaConfig::deadline_margin` | 1 s | Las peticiones terminan este tiempo antes del plazo de la invocación (máximo 60 s) |
| `LambdaConfig::start_timeout` | 8 s | Tiempo total que tienen los plugins para arrancar durante el init (1 ms a 15 min) |
| `LambdaConfig::shutdown_timeout` | 300 ms | Tiempo que tienen los plugins para apagarse tras `SIGTERM` (1 ms a 2 s) |
| `ServerConfig::max_body_bytes` | 1 MiB | Cuerpos de petición decodificados mayores reciben 413 |
| `ServerConfig::request_timeout` | 30 s | Plazo del handler (408); ponlo por debajo del timeout de la función |

Los límites propios de Lambda siguen aplicando: 6 MB para payloads de
petición y respuesta en invocaciones síncronas, y el timeout de la función
(API Gateway deja de esperar a los 29 s en APIs REST por defecto y a los 30 s
en APIs HTTP).

**Streaming.** API Gateway no transmite las respuestas de Lambda por partes,
así que una respuesta de server-sent events de `fox_framework::streaming` se
reúne en un solo cuerpo y se envía una vez: cuando se sueltan todos los
emisores, termina la vida del stream o vence el plazo de la petición, lo que
ocurra primero. Un stream que nunca termina por sí solo (heartbeats) devuelve
por tanto sus eventos al vencer el plazo, y la invocación se factura hasta
entonces: en Lambda, prefiere handlers SSE que terminen, o respuestas
normales. Los presupuestos de bytes y eventos del stream siguen aplicando. Los WebSockets necesitan una conexión y fallan con
500; las APIs WebSocket de API Gateway son otro modelo de eventos y no están
soportadas.

## Plugins

Una app con [plugins](plugin-api.md) funciona sin cambios. `FoxLambda::run` los
arranca en orden durante la fase init de Lambda, antes de pedir el primer
evento, dentro de `LambdaConfig::start_timeout` en total (cada plugin conserva
además su propio `Plugin::start_timeout`). Si uno falla, los ya arrancados se
apagan dentro de `LambdaConfig::shutdown_timeout` más, así que el init dura
como máximo `start_timeout + shutdown_timeout` (8,3 s por defecto, por debajo
del límite de 10 s de Lambda); el error se registra en el log y `run` devuelve `LambdaError::Plugin`
sin pedir eventos: el init falla de forma visible en vez de responder 503.
Llama tú a `FoxLambda::start` si procesas eventos con `handle` en lugar de
`run`; hasta que los plugins arrancan, cada petición recibe 503.

Después `run` escucha `SIGTERM` con `fox_framework::shutdown_signal` y, al
recibirlo, apaga los plugins en orden inverso dentro de
`LambdaConfig::shutdown_timeout` antes de volver. Lambda solo envía `SIGTERM`
si hay al menos una extensión registrada (por ejemplo una capa de
telemetría). Sin ninguna, el entorno se congela y se termina sin señal, así
que los plugins no deben depender del apagado (vacía los datos en cada
invocación si no se pueden perder). Las apps sin plugins no instalan ningún
manejador de señales. `FoxLambda::new` exige que los `shutdown_floor` sumen
menos que `shutdown_timeout`. Con
`OtelPlugin`, vacía en cada invocación: exportar métricas puede tardar 5 s sea
cual sea `flush_timeout`.

## Errores

`LambdaError` es `Config` (`LambdaConfig` inválida), `UnsupportedEvent`,
`Runtime` (falló el cliente del runtime), `Plugin` (un plugin no pudo arrancar
o apagarse) y `ShutdownFloor` (informado como `Fox.Config`). Los errores de función se informan a Lambda con los tipos
`Fox.Config`, `Fox.UnsupportedEvent`, `Fox.Runtime` y `Fox.Plugin`. Los
errores de los handlers no son errores de función: son respuestas HTTP (`500`
con el cuerpo genérico habitual para `HttpError::internal`).

## Runtime y dependencias

El bucle es el cliente oficial
[`lambda_runtime`](https://crates.io/crates/lambda_runtime), sin features por
defecto: habla HTTP plano con la API del runtime en el host local, así que no
hay pila TLS ni OpenSSL. Lee las variables que define Lambda
(`AWS_LAMBDA_RUNTIME_API`, `AWS_LAMBDA_FUNCTION_NAME`, …) y entra en pánico si
faltan, así que `run` solo funciona dentro de Lambda o de un emulador como
`cargo lambda watch`. `FoxLambda::handle` (sin plazo de invocación) y
`FoxLambda::handle_until` reciben un evento como JSON; así es como los tests
prueban todo sin AWS. El crate en sí no lee variables: el stage y la
ruta base son configuración explícita.

## Despliegue con SAM

[`deploy/lambda`](../../deploy/lambda/template.yaml) contiene una plantilla de
AWS SAM: una función `arm64` sobre `provided.al2023` detrás de una API HTTP,
una Function URL opcional (`AWS_IAM` por defecto; `NONE` la hace pública) y
un grupo de logs con 14 días de retención. La función es el ejemplo `hello`
del crate.

```sh
rustup target add aarch64-unknown-linux-musl
cargo install cargo-zigbuild
deploy/lambda/build.sh
cd deploy/lambda && sam deploy --guided
```

`build.sh` escribe un `bootstrap` estático en `deploy/lambda/build/`.
`BUILDER="cargo build"` usa Cargo sin más cuando hay un linker cruzado para
musl configurado, y `TARGET=x86_64-unknown-linux-musl` compila para x86_64
(cambia también `Architectures`). Para una API REST, usa un evento `Api` y
añade `BinaryMediaTypes: ["*~1*"]` a la API para que lleguen las respuestas
binarias.
