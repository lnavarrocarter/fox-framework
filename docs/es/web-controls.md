# Controles HTTP opcionales

[English](../en/web-controls.md) · [Alcance aprobado](sites-web.md)

## Superficie H4-B entregada

La característica predeterminada `server` exporta `fox_framework::web`. Ofrece
CORS, cuotas por IP del par TCP locales al proceso y recursos públicos inmutables
en memoria. Nada se instala automáticamente. Las compilaciones solo de núcleo o
WASM no compilan este módulo. No proporciona autenticación, protección CSRF ni TLS.

Este bloque **no** completa H4: composición compartida, SSR, validación tipada,
referencia de API renderizada con Fox/OpenAPI y observabilidad de transporte son
trabajos separados. El contrato aprobado sigue en [sites-web.md](sites-web.md).

## Integración

El ejemplo construye una aplicación; sus API existentes `bind`/`serve_until`
permiten ejecutarla. El orden de registro es el de las solicitudes. El limitador
envuelve CORS: las preverificaciones, denegaciones CORS, rutas inexistentes y
errores del manejador consumen cuota. Los rechazos del limitador no ejecutan el
middleware CORS interior.

```rust
use fox_framework::{
    App, FoxFactory, HttpError, Method, ServerConfig, middleware, text,
    web::{Cors, CorsConfig, RateLimitConfig, RateLimiter, StaticAsset, StaticAssets},
};

fn application() -> Result<App, Box<dyn std::error::Error>> {
    let cors = Cors::new(CorsConfig {
        origins: vec!["https://client.example".into()],
        methods: vec![Method::GET, Method::HEAD],
        headers: vec!["X-Token".into()],
        credentials: true,
    })?;
    let limiter = RateLimiter::new(RateLimitConfig {
        capacity: 20,
        refill_per_second: 2.0,
        ..RateLimitConfig::default()
    })?;
    let assets = StaticAssets::new([StaticAsset::new(
        "/assets/app.css",
        "body { color: navy; }",
        "text/css; charset=utf-8",
    )])?;
    let app = FoxFactory::create(ServerConfig::default())?
        .middleware(middleware::security_headers)
        .middleware(move |request, next| {
            let limiter = limiter.clone();
            async move { limiter.run(request, next).await }
        })
        .middleware(move |request, next| {
            let cors = cors.clone();
            async move { cors.run(request, next).await }
        })
        .route(Method::GET, "/health", |_| async {
            Ok::<_, HttpError>(text("ok"))
        })?;
    Ok(assets.mount(app)?)
}
```

### CORS

`Cors::new(CorsConfig)` valida listas de orígenes y métodos no vacías. Los
orígenes deben ser HTTP(S) canónicos exactos: sin ruta, barra final, información
de usuario, consulta, fragmento, comodín ni origen opaco `null`. La forma canónica
usa hosts en minúsculas y omite puertos predeterminados. No hay reflexión
automática: la respuesta usa el valor configurado que coincide. Se rechazan
métodos y encabezados comodín, incluso sin credenciales. Los nombres de
encabezados se validan y comparan sin distinguir mayúsculas; los métodos sí las
distinguen.

Las solicitudes con `Origin` deben coincidir en origen y método. OPTIONS con
`Access-Control-Request-Method` es una preverificación: su método y cada
encabezado solicitado, separado por comas, deben estar permitidos. Los campos
Origin o de preverificación repetidos, tokens inválidos y políticas no
permitidas producen 403 sin ejecutar el manejador. Una preverificación válida
devuelve 204. Las respuestas permitidas, incluidos errores sanitizados del
manejador, reciben allow-origin y, si corresponde, allow-credentials. Se conservan
los encabezados existentes del manejador o de seguridad.

`Vary: Origin` se combina sin sobrescribir campos existentes, también en
denegaciones y solicitudes sin Origin, para evitar mezclar resultados en cachés.
Las preverificaciones añaden variación por request-method y request-headers.
Se respetan campos existentes sin distinguir mayúsculas y `Vary: *`. Sin Origin
se ejecuta el manejador normal y no se añaden encabezados access-control. Sin este
middleware, Fox no añade encabezados CORS ni sus campos Vary. La aplicación por
el navegador no controla clientes ajenos al navegador; no es autenticación ni
protección CSRF.

### Limitación de solicitudes

`RateLimiter::new(RateLimitConfig)` inicia cada IP con un depósito lleno.
La capacidad es un número positivo de tokens `u32`; la reposición es finita y
positiva, en tokens por segundo. Se rechazan límites de claves cero, duraciones
no representables o redondeadas a cero y desbordamientos del reloj monotónico.
Valores predeterminados: capacidad 100, reposición 10 tokens/segundo y como máximo
**4.096** claves.

Cada solicitud admitida consume un token, aunque luego un control o manejador la
rechace. Agotar la cuota devuelve 429 explícito con `Retry-After` en segundos
enteros redondeados hacia arriba (mínimo uno). Si el almacenamiento está lleno,
una IP nueva recibe 503: no hay omisión del límite ni expulsión de cuotas activas.
Al admitir una clave nueva con almacenamiento lleno pueden recuperarse depósitos
completamente repuestos en orden determinista de IP. Un reloj que retrocede o un
bloqueo envenenado también produce 503.

Los clones comparten un mapa sincronizado acotado; las instancias independientes
tienen cuotas independientes. El tiempo proviene de `std::time::Instant`; ningún
bloqueo abarca un await. La clave usa la IP real del par TCP, no el puerto,
`Forwarded` ni `X-Forwarded-For`. Tras un proxy inverso, sus clientes comparten
la cuota del proxy. No se proporcionan interpretación de proxies confiables ni
políticas por identidad autenticada. El middleware no cubre fallos de transporte
rechazados antes del despacho a la aplicación.

### Cuotas compartidas

`RateLimiter::with_store(config, store)` guarda los buckets en un `QuotaStore`
en lugar del mapa local del proceso, así que todos los procesos que usan el
mismo almacén aplican una sola cuota por IP. El almacén debe consumir el token
de forma atómica con la capacidad y la recarga del limitador; `max_keys` no
aplica, porque los almacenes caducan los buckets inactivos.
`Limited { retry_after_seconds }` se convierte en 429 con `Retry-After` (al
menos un segundo), y un error del almacén en 503 sin detalles. El crate
[`fox-redis`](redis.md) proporciona un almacén Redis.

### Instantáneas estáticas

`StaticAssets::new` consume entradas propias `StaticAsset` (ruta, `Bytes`
inmutables y MIME explícito), validando todo el manifiesto antes del montaje.
`StaticAssets::mount(&self, App) -> Result<App, RouteError>` registra rutas GET
exactas; el servidor existente ofrece HEAD sin cuerpo con longitud y MIME de GET.
Las rutas inexistentes devuelven 404; otros métodos, 405 con `Allow: GET, HEAD`.
No hay listado de directorios, montaje por prefijo ni búsqueda alternativa.

La raíz exacta `/` es válida solo como instantánea de bytes publicada
explícitamente; no implica búsqueda de índice ni listado de directorios.
Las demás rutas de publicación deben comenzar con `/`, contener al menos un segmento
no vacío y usar solo letras/dígitos ASCII, `-`, `_`, `.`, `~` y `/`. Se permite
una barra final para rutas explícitas como `/en/`; no implica redirección ni
búsqueda de índice, y `/en` sigue siendo una ruta distinta. Se rechazan segmentos
interiores vacíos, segmentos punto u ocultos, `~` final, barras
inversas, escapes porcentuales, consultas, fragmentos y parámetros/comodines del
enrutador. Los duplicados y colisiones sin distinguir mayúsculas ASCII fallan al
construir el manifiesto; las solicitudes sí distinguen mayúsculas. El montaje usa
las reglas normales de conflicto y precedencia de `App.route`: GET duplicados
fallan y rutas HEAD explícitas existentes conservan su prioridad. Evite rutas
de aplicación superpuestas.

Una guarda conservadora rechaza nombres de código, configuración, entorno o
credenciales, incluidos `src`, `config`, `env`, `credentials`, `secrets`, nombres
de claves SSH, manifiestos Cargo/package y extensiones de código, configuración,
claves o respaldo como `.fox`, `.rs`, `.ts`, `.map`, `.toml`, `.yaml`, `.env`,
`.pem`, `.key`, `.db` y `.bak`. Es una guarda de nombres, **no inspección de
contenido**: el llamador nunca debe etiquetar bytes privados como recurso
público inocente. MIME debe indicar tokens `tipo/subtipo`, con parámetros
opcionales cuyos valores sean tokens como `charset=utf-8`; no se aceptan
comodines, parámetros entre comillas ni inyección de encabezados.

No hay acceso al sistema de archivos en ejecución ni un segundo resolvedor de
rutas. El cargador de sitios debe validar confinamiento/enlaces simbólicos
**antes** de crear la instantánea; `StaticAssets` no promete confinamiento del
sistema de archivos. No se implementan respuestas de rango, solicitudes
condicionales, compresión, deducción automática de MIME ni comportamiento CDN.

## Verificación focalizada

Ejecute desde el repositorio con la cadena aislada existente:

```sh
export CARGO_HOME=/home/lnavarrocarter/.copilot/session-state/aefed6bc-35fc-4dbc-866f-fba266c5145d/files/cargo
export RUSTUP_HOME=/home/lnavarrocarter/.copilot/session-state/aefed6bc-35fc-4dbc-866f-fba266c5145d/files/rustup
export PATH="$CARGO_HOME/bin:$PATH"
cargo test --lib web::tests
cargo test --test web --test http
cargo clippy --lib --test web -- -D warnings
cargo test --no-default-features --lib web::tests --test web
```

Las pruebas unitarias avanzan un reloj privado sin esperas reales, cubren
almacenamiento acotado/recuperación y fallos de reloj, cuotas compartidas
concurrentes y configuración inválida. Las pruebas TCP reales cubren
CORS/Vary/errores, resultados 429/503 por IP real sin XFF y GET/HEAD/404/405
estáticos.
