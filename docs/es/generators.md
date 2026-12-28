# Generadores: `fox gen route|plugin|adapter`

[Guía](index.md) | [English](../en/generators.md)

`fox gen` añade una ruta, un plugin o un adapter a un proyecto creado con
[`fox new`](getting-started.md) ([#147](https://github.com/lnavarrocarter/fox-framework/issues/147)).
Escribe código idiomático que compila, pasa `cargo fmt --check`,
`cargo clippy -D warnings` y sus propios tests, y lo registra en
`pub fn app` para que [`fox inspect`](inspect.md) lo liste. Un agente de
código y una persona obtienen el mismo código con el mismo comando, y ven
cada cambio como un diff antes de que se escriba nada. Estado:
**experimental**; el plan JSON está versionado y es estable dentro de
`format_version` 1.

```sh
fox gen route users --method GET --path /users/:id
fox gen route users --method GET --path /users/:id --write
fox gen plugin audit_log --write
fox gen adapter billing --timeout-ms 2000 --write
fox gen route users --json
```

## Simulación, `--write` y `--force`

Sin `--write`, `fox gen` es una **simulación** (dry run): lee el proyecto,
imprime el diff unificado de cada archivo que crearía o cambiaría y no
escribe nada. No existe la opción `--dry-run`; pasarla es un error de uso
que lo explica. La simulación es el comportamiento por defecto porque es el
paso seguro y revisable para los dos lectores: un agente puede mostrar o
comprobar el diff, una persona puede leerlo, y cambiar el proyecto siempre
exige una opción explícita.

- `--write` aplica el plan. Primero comprueba que cada archivo sigue como
  estaba al planificar (si no, `FOX-G0013` y no se escribe nada); después
  escribe cada archivo en un archivo temporal junto a su destino y los
  renombra a su sitio. Si algún paso falla, restaura los archivos ya
  reemplazados y borra los temporales, así que el proyecto cambia por
  completo o no cambia (`FOX-G0014` dice cuál de los dos).
- Un archivo existente nunca se sobrescribe sin `--force`. Los módulos
  generados son archivos nuevos; pedir uno que ya existe es `FOX-G0003`.
  Con `--force` el archivo del módulo se regenera (acción `overwrite`, que
  pierde lo que hayas editado en él) y sus líneas de registro, que ya
  están, no se añaden otra vez.
- `--json` imprime el plan como JSON en vez de texto (ver más abajo).
- `--project <dir>` indica el proyecto; por defecto, el directorio actual.
  El comando del plan lo repite, así que la línea `Apply with:` impresa
  escribe en el mismo proyecto si se ejecuta desde el mismo directorio.

Código de salida: 0 si se planificó (o se escribió), 1 si se rechazó, con
diagnósticos, 2 por un error de uso (opción desconocida, falta el nombre).
`fox gen route --help` lista todas las opciones.

## Qué escribe cada generador

Cada generador escribe un módulo con tests, lo declara, lo registra con una
línea en `pub fn app` y activa en `Cargo.toml` lo que necesita. Cada
`<name>` va en snake_case y se convierte en el nombre del módulo.

| Comando | Opciones (por defecto) | Archivos nuevos | Registra |
| --- | --- | --- | --- |
| `fox gen route <name>` | `--method GET\|POST\|PUT\|PATCH\|DELETE` (`GET`), `--path` (`/<name con - en vez de _>`) | `src/routes/<name>.rs`, `src/routes.rs` la primera vez | la ruta |
| `fox gen plugin <name>` | `--path` de su ruta (`/<name con - en vez de _>`), `--depends-on <plugin>` repetible | `src/plugins/<name>.rs`, `src/plugins.rs` | el plugin `<name con - en vez de _>` y su ruta `GET` |
| `fox gen adapter <name>` | `--timeout-ms 1-5000` (`2000`) | `src/adapters/<name>.rs`, `src/adapters.rs` | el health check `<name>`; el primer adapter además monta `GET /healthz` y `GET /readyz` |

**Ruta.** `src/routes/<name>.rs` contiene `pub const METHOD`,
`pub const PATH`, `pub fn register(app: App) -> Result<App, RouteError>` y
`pub async fn handle(request: Request) -> Result<Response, HttpError>`, que
responde JSON con el patrón de la ruta en `route` y los parámetros de la
ruta dentro de `params` (así un parámetro llamado `route` no puede
reemplazar una clave); las rutas `POST`, `PUT` y `PATCH` además leen un
cuerpo JSON y lo devuelven en `received`. Sus tests ejecutan la ruta sola con `App::into_dispatcher()` (la
cadena completa de la petición, sin socket) y comprueban que `app()` la
registra.

**Plugin.** `src/plugins/<name>.rs` sigue el [ADR de plugins](plugins.md):
un `Config` explícito con `validate()` y un `Default`, comprobado en el
constructor; un servicio `State` y una ruta `GET` añadidos en `register`,
que no hace I/O; `start` y `shutdown` para el trabajo asíncrono; y
`depends_on` cuando se pasa `--depends-on`. `register(app)` usa
`Config::default()`, y `register_with(app, config)` recibe una
configuración construida en `main`. Activa la feature `plugins`. Sus tests
arrancan la app tal como la construye `pub fn app`, llaman a la ruta, la
detienen y comprueban los límites de la configuración. Una dependencia
tiene que ser un plugin creado con `fox gen plugin` y ya registrado, para
que el orden de registro siga siendo un orden de arranque válido.

**Adapter.** `src/adapters/<name>.rs` sigue el
[contrato de adapters](adapters.md): un `Config` (`endpoint`, `api_key`,
`timeout`) con límites acotados y `validate()`, que nunca se lee del
entorno; `api_key` oculto en `Debug`; un `Error` tipado con
`From<Error> for HttpError` (500 por configuración, 503 si el servicio no
está disponible); un `Client`; y un health check `Health` obligatorio con
el timeout de la configuración, registrado en la app. Activa la feature
`health`. El primer adapter además añade
`let app = app.health_endpoints(fox_framework::health::HealthConfig::default())?;`
después de su línea de registro, que monta la liveness en `GET /healthz` y
la readiness en `GET /readyz` ([salud](health.md)); los checks de los
adapters siguientes se suman al mismo informe de readiness, y la línea no se
vuelve a añadir, tampoco si `src/lib.rs` ya llama a `health_endpoints(`. El
`Client::ping` generado no hace ninguna llamada de red: devuelve
`Error::NotImplemented`, así que `GET /readyz` responde `503` (**falla
cerrada**) hasta que escribas ahí la llamada más barata del servicio y añadas el crate
que necesite. Sus tests comprueban los límites de la configuración, la
ocultación del secreto y el registro del health check.

El timeout del adapter es de 5 s como máximo (`--timeout-ms` de 1 a 5000, y
`MAX_TIMEOUT` en el módulo generado): `HealthConfig::default()` da al
endpoint de readiness un `total_timeout` de 5 s, que limita cada check, así
que un timeout mayor nunca tendría efecto. Para permitir más, sube a la vez
el `total_timeout` de esa línea `health_endpoints` y `MAX_TIMEOUT`.

Cada módulo generado documenta qué cambiar y qué mantener coherente. El
código generado no tiene ningún `TODO` que rompa la compilación.

## Puntos de inserción

`fox gen` nunca edita código arbitrario. Escribe archivos nuevos y solo
cambia los existentes en estos lugares documentados:

- `src/lib.rs`: una línea `pub mod routes;` (o `plugins`, `adapters`) justo
  encima del marcador `// fox:gen:modules`, en el orden de bytes en que
  rustfmt ordena las declaraciones de módulos (`v10` antes que `v2`: la
  ordenación por versión del estilo 2024 se aplica a las listas `use`, no a
  las líneas `mod`), y una línea
  `let app = <module>::<name>::register(app)?;` justo encima de
  `// fox:gen:register`, con la sangría del marcador, para que los registros sigan el orden de generación (y, con el primer
  adapter, la línea `health_endpoints` de arriba). Una declaración con
  cualquier visibilidad (`mod routes;`, `pub(crate) mod routes;`) cuenta
  como presente.
- `src/routes.rs`, `src/plugins.rs`, `src/adapters.rs`: los crea `fox gen`
  con su propio marcador `// fox:gen:modules`, que recibe las líneas
  `pub mod <name>;`.
- `Cargo.toml`: la línea `fox-framework` de `[dependencies]`, si ocupa una
  sola línea (`"<version>"` o `{ ... }`), recibe las `features` que hacen
  falta; y las dev-dependencies `http` y `http-body-util` que usan los tests
  se añaden después de `[dev-dependencies]` (o en una tabla nueva al final) si faltan. Una clave con punto
  (`http.workspace = true`) o una tabla `[dev-dependencies.http]` cuenta como presente. Las cabeceras de tabla
  se leen como las lee TOML: `[ dev-dependencies ]`, `["dev-dependencies"]`
  y `[dev-dependencies] # tests` son la misma tabla, y una cabecera que no
  puede leer, o una tabla repetida, es `FOX-G0010`.

Una línea que ya está no se añade otra vez. `fox new` escribe los dos
marcadores y las dev-dependencies:

```rust
use fox_framework::{App, FoxFactory, Method, ServerConfig, json, middleware};
use serde_json::json;

// fox:gen:modules (`fox gen` adds `pub mod` lines above this line)

pub fn app(config: ServerConfig) -> Result<App, Box<dyn std::error::Error>> {
    let app = FoxFactory::create(config)?
        .middleware(middleware::request_logging)
        .route(Method::GET, "/", |_| async {
            json(&json!({ "message": "Hello Fox!" }))
        })?;
    // fox:gen:register (`fox gen` adds `let app = ...;` lines above this line)
    Ok(app)
}
```

Un marcador que falta o está repetido es `FOX-G0009`, con la línea exacta
que hay que añadir y dónde: los proyectos creados antes de `fox gen`, o a
los que se quitaron los marcadores, necesitan añadir una vez las dos líneas
de arriba. Una tabla `[dependencies.fox-framework]`, una entrada en varias
líneas, un comentario al final o `workspace = true` es `FOX-G0010`, que
nombra las features que hay que añadir a mano. También se rechaza la
estructura `src/routes/mod.rs`: los módulos generados se listan en
`src/routes.rs`.

Cada ruta de archivo que `fox gen` lee o escribe es una ruta relativa simple
dentro de la raíz del proyecto. Un enlace simbólico en el camino (por
ejemplo `src/routes` apuntando a otro sitio) es `FOX-G0011`, así que un
enlace no puede desviar una escritura fuera del proyecto.

## Nombres y colisiones

`<name>` es una letra ASCII minúscula seguida de minúsculas, dígitos y `_`
sueltos, de 48 bytes como mucho y sin `_` al final (`FOX-G0001`, con una
sugerencia como `user_audit` para `userAudit`). Las palabras clave de Rust,
incluida `gen`, y los crates que usa el código generado (`std`, `http`,
`serde_json`, `tokio`...) son `FOX-G0002`, igual que `routes`, `plugins`
y `adapters`, las propias listas de módulos (`routes::routes` no pasa el
lint `module_inception` de clippy).

Una ruta empieza por `/`, no tiene segmentos vacíos ni `/` al final, ocupa
200 bytes como mucho y tiene segmentos de `A-Z a-z 0-9 . _ ~ -` o `:param`
con un nombre en snake_case usado una sola vez (`FOX-G0005`). La ruta de un
plugin no lleva parámetros. Antes de planificar, `fox gen` busca en `src/`
rutas con el mismo método y la misma forma (segmentos literales iguales,
parámetros en los mismos sitios), como las compara el router de Fox: un
`Method::GET, "/path"` literal (como en `.route(Method::GET, "/path", ...)`)
o el `METHOD` y `PATH` de un módulo generado. Una coincidencia es
`FOX-G0006`, que nombra el archivo. Una vez montados los endpoints de
salud, también se rechaza una ruta `GET` en `/healthz` o `/readyz`, y un
adapter se rechaza mientras una ruta literal ocupe alguna de las dos. Las
rutas construidas de otra forma se comprueban igualmente cuando se ejecuta
`app()`, que es lo que hacen los tests generados.

Un plugin de `--depends-on` solo cuenta como registrado por su línea
generada exacta, `let app = plugins::<name>::register(app)?;`, dentro de
`pub fn app`, encima del marcador de registro y fuera de comentarios.

## El plan JSON

`fox gen ... --json` imprime un objeto, descrito por
[`docs/contracts/gen-plan-v1.schema.json`](../contracts/gen-plan-v1.schema.json).
Se imprime el mismo objeto en una simulación, una escritura y un rechazo.

```json
{
  "format_version": 1,
  "kind": "fox.gen.plan",
  "generator": "route",
  "name": "users",
  "mode": "dry_run",
  "written": false,
  "command": "fox gen route users --method GET --path /users/:id",
  "registers": {"module": "routes::users", "method": "GET", "path": "/users/:id", "plugin": null, "health_check": null},
  "features": [],
  "files": [
    {"path": "src/lib.rs", "action": "modify", "diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ ...", "content": "..."},
    {"path": "src/routes.rs", "action": "create", "diff": "--- /dev/null\n+++ b/src/routes.rs\n@@ ...", "content": "..."},
    {"path": "src/routes/users.rs", "action": "create", "diff": "...", "content": "..."}
  ],
  "next_steps": ["cargo fmt --check", "cargo clippy --all-targets -- -D warnings", "cargo test", "fox inspect"],
  "diagnostics": []
}
```

- `command` es la petición con todas las opciones explícitas, también
  `--project` si se indicó, con cada valor entre comillas para un shell
  POSIX cuando hace falta (`--project 'my app'`): ejecútala con `--write`
  para aplicar el plan. `files` va ordenado por ruta; `action` es
  `create`, `modify` u `overwrite`; `diff` es un diff unificado con tres
  líneas de contexto (desde `/dev/null` para archivos nuevos) y `content` el
  archivo nuevo completo.
- Un plan rechazado tiene `diagnostics` (todos los problemas encontrados a
  la vez, cada uno con `code`, `message`, `hint` y `file`), `features`,
  `files` y `next_steps` vacíos, `command` y `registers` a null, y `written`
  a false. Un `--write` que falla (`FOX-G0013`, `FOX-G0014`) se informa
  igual, con `mode` `write`; el esquema exige esta forma. Corrige según
  `code` y `hint`, no analizando `message`.
- El plan es determinista: el mismo proyecto y la misma petición dan los
  mismos bytes.

## Errores

| Código | Cuándo |
| --- | --- |
| `FOX-G0001` | El nombre no está en snake_case o pasa de 48 bytes |
| `FOX-G0002` | El nombre es una palabra clave de Rust, un crate que usa el código generado, o `routes`, `plugins` o `adapters` |
| `FOX-G0003` | El archivo del módulo existe y no se pasó `--force` |
| `FOX-G0004` | El método no es GET, POST, PUT, PATCH ni DELETE |
| `FOX-G0005` | La ruta no se acepta |
| `FOX-G0006` | Ya hay registrada una ruta con el mismo método y la misma forma |
| `FOX-G0007` | Un plugin de `--depends-on` no es un plugin generado y registrado |
| `FOX-G0008` | El directorio no es un proyecto creado con `fox new` |
| `FOX-G0009` | Falta un marcador de inserción o está repetido |
| `FOX-G0010` | No se puede editar la dependencia `fox-framework` |
| `FOX-G0011` | Una ruta sale del proyecto por un enlace simbólico |
| `FOX-G0012` | El valor de una opción está fuera de rango o repetido (por ejemplo, `--timeout-ms` por encima de 5000) |
| `FOX-G0013` | Un archivo planificado cambió antes de que `--write` lo escribiera |
| `FOX-G0014` | La escritura falló; se restauraron los archivos ya escritos |

Cada código tiene su explicación y su corrección en el
[catálogo de diagnósticos](diagnostics.md) (sección "Generators").

## Por MCP

[`fox mcp`](mcp.md) sirve la simulación como la herramienta de solo lectura
`fox_gen_plan`, con los mismos argumentos y el mismo plan JSON; su `command` nombra el
proyecto por su ruta absoluta, así que funciona desde cualquier directorio.
Nunca escribe: un agente aplica un plan ejecutando su `command` con `--write`, y
su cliente lo muestra y pregunta antes, como con cualquier otro comando.

## Límites

- Solo hay generadores para rutas, plugins y adapters; los middleware, las
  APIs JSON (`JsonApi`) y las plantillas se escriben a mano.
- `fox gen` añade; no renombra ni borra un módulo generado. Para quitar
  uno, borra su archivo y sus dos líneas.
- `register(app)` usa el `Default` de cada configuración, porque
  `pub fn app` solo recibe un `ServerConfig`. Para configurar un plugin o un
  adapter desde el entorno, léelo en `main`, pasa la configuración a `app`
  y llama a `register_with`.
- La búsqueda de rutas solo ve rutas literales; ver más arriba.
