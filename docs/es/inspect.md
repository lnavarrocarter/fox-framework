# Inspect: la app como estructura

[Guía](index.md) | [English](../en/inspect.md)

`fox inspect` describe una aplicación Fox como datos: sus rutas, middleware,
plugins, health checks, documento OpenAPI, features activas y el esquema de
su configuración ([#144](https://github.com/lnavarrocarter/fox-framework/issues/144)).
Es como un agente de código, o una persona nueva en el código, aprende qué es
una app sin leerla entera, y como cualquiera de los dos comprueba un cambio
después. Estado: **experimental**; la forma del JSON está versionada y es
estable dentro de `format_version` 1.

```sh
fox inspect            # a short summary
fox inspect --json     # the full description, as JSON
fox inspect path/to/app --json -- --offline --bin api
```

## Cómo funciona

Un CLI no puede ver por sí solo las rutas de un programa Rust compilado, así
que la aplicación lo permite de forma explícita:

1. La biblioteca construye la descripción. `App::describe()` devuelve un
   `AppDescription` y es pura: no hace bind, no arranca plugins, no ejecuta
   health checks, no llama handlers, no conecta nada y no lee el entorno.
2. El `main` de la app llama a `fox_framework::inspect::maybe_describe(&app)`
   después de construir la app y antes de `bind`. Si el proceso se lanzó con
   `--fox-describe` como único argumento, imprime la descripción como una
   línea de JSON y devuelve `Ok(true)`, y `main` retorna. Si no, devuelve
   `Ok(false)` y no imprime nada. `--fox-describe` con otros argumentos es un
   error, nunca un arranque silencioso del servidor.
3. `fox inspect` resuelve el binario con `cargo metadata`, lo compila con
   `cargo build`, lo ejecuta con `--fox-describe` y toma la última línea de
   stdout que sea un objeto JSON con `format_version`, así que las líneas de
   log impresas antes o después de la descripción no la rompen.

```rust,ignore
let app = FoxFactory::create(config)?
    .middleware(middleware::request_logging)
    .route(Method::GET, "/", |_| async { Ok(text("hello")) })?;
// `fox inspect` runs the app with `--fox-describe`: print the app's
// structure as JSON and stop before binding anything.
if fox_framework::inspect::maybe_describe(&app)? {
    return Ok(());
}
let server = app.bind().await?;
```

Los proyectos creados con `fox new` ya hacen esta llamada. No hay variable de
entorno ni comportamiento oculto: el flag es un argumento de línea de
comandos que solo lee `maybe_describe`, y una app sin la llamada lo ignora.

El código de `main` anterior a la llamada sí se ejecuta, así que deja la
llamada después de la última ruta, middleware y plugin, y antes de cualquier
cosa que haga bind o conecte. Los plugins conectan en `Plugin::start`, que
`describe` nunca llama.

### Por qué este mecanismo

- Una lectura estática del código perdería rutas añadidas por plugins,
  bucles o funciones auxiliares; la descripción de la propia app es exacta.
- Ejecutar el binario real con un flag responde desde el mismo build que
  atendería peticiones, con las mismas features.
- Una llamada explícita deja el comportamiento visible en `main`, donde un
  agente o un revisor lo lee. Un hook oculto, o una variable de entorno,
  podría hacer que un proceso de producción imprima en lugar de servir.

## Opciones y fallos

- `<directory>` es por defecto el directorio actual, que debe contener
  `Cargo.toml`.
- `--timeout <seconds>` acota la ejecución de la app (30 por defecto, como
  mucho 3600).
- `--build-timeout <seconds>` acota `cargo build` (600 por defecto, como
  mucho 86400); un build más lento se detiene y el error nombra esta opción.
- `--assume-opt-in` omite la comprobación estática descrita abajo, para
  apps que llaman a `maybe_describe` a través de un wrapper o desde otro
  crate. El riesgo: el binario se ejecuta, y puede empezar a servir, hasta
  que imprima una descripción o pase `--timeout`; entonces se detiene junto
  con todo proceso que haya lanzado.
- Los argumentos tras `--` van a `cargo build`, por ejemplo `--offline`,
  `--release`, `--features ...` o `--bin <name>` cuando el proyecto tiene
  varios binarios. Salvo que pases `-p`, `fox inspect` añade
  `-p <package>` para el binario seleccionado, así que se encuentra un
  binario fuera de los `default-members` de un workspace virtual.
- `cargo` se toma de la variable `CARGO` que cargo define para sus
  subprocesos, o si no del `PATH`.

Todo fallo sale con estado 1 y explica qué hacer:

- Si el binario seleccionado nunca llama a `maybe_describe(` (o
  `maybe_describe_with(`, o a un nombre importado con
  `use ...::maybe_describe as nombre`), `fox inspect` se detiene **antes de
  compilar o ejecutar nada** e imprime la línea que hay que añadir y la
  salida `--assume-opt-in`. Solo lee el crate de ese binario y el crate de
  biblioteca de su paquete: el archivo raíz y los archivos alcanzables por
  declaraciones `mod` (incluidos `#[path]` y atributos en la misma línea),
  ignorando comentarios y cadenas. La llamada de otro binario no cuenta, ni
  los wrappers ni las llamadas en otros crates: para esos, usa
  `--assume-opt-in`.
- Si el binario termina sin imprimir una descripción, o no termina dentro
  del timeout (probablemente empezó a servir), se detiene y se imprime la
  misma pista. En Unix la app corre en su propio grupo de procesos, y se
  detiene el grupo entero, incluido cualquier proceso que haya lanzado y que
  aún tenga abierta su salida. SIGINT (Ctrl-C), SIGTERM, SIGHUP (se cerró
  la terminal) o SIGQUIT sobre `fox inspect` también detienen ese grupo
  antes de que `fox inspect` termine. SIGKILL no se puede capturar: si
  `fox inspect` muere así, la app sigue corriendo. `PR_SET_PDEATHSIG` de
  Linux lo evitaría, pero activarlo en el hijo requiere código `unsafe`,
  que el CLI prohíbe. El grupo se señala
  desde el propio proceso, y solo mientras su líder no ha sido recogido
  (reaped), así que su id aún no puede pertenecer a otro grupo. Si no se
  puede señalar el grupo, o en plataformas sin grupos de procesos, solo se
  detiene la app y `fox inspect` imprime un aviso que lo dice.
- La salida se lee a medida que llega. Un proceso que la app lanzó fuera de
  su grupo de procesos (un daemon con `setsid`, por ejemplo) puede mantener
  stdout abierto después de que la app termine; `fox inspect` conserva lo
  leído en 5 segundos y, si no contiene una descripción, dice que la salida
  quedó cortada.
- Una descripción con un `format_version` desconocido nombra la versión y
  pide el CLI `fox` correspondiente.

## La descripción

La forma del JSON se publica como JSON Schema en
[`docs/contracts/app-description-v1.schema.json`](../contracts/app-description-v1.schema.json);
los tests validan contra él la salida golden. Dentro de `format_version` 1 se
pueden añadir campos; quitar un campo o cambiar su significado sube la
versión. `fox inspect --json` imprime las claves de los objetos en orden
alfabético; ese orden no tiene significado. Salida abreviada para una app
creada con `fox new`:

```json
{
  "format_version": 1,
  "fox_version": "2.0.0-beta.1",
  "features": ["server"],
  "routes": [
    {"method": "GET", "path": "/", "name": null, "openapi": false, "plugin": null},
    {"method": "GET", "path": "/hello/:name", "name": null, "openapi": false, "plugin": null}
  ],
  "middleware": [
    {"name": "fox_framework::middleware::request_logging", "plugin": null},
    {"name": "fox_framework::middleware::security_headers", "plugin": null}
  ],
  "plugins": {"format_version": 1, "plugins": []},
  "health": {"endpoints": null, "checks": []},
  "openapi": null,
  "telemetry": {"custom_hook": false, "observability": false},
  "config": [
    {
      "name": "ServerConfig",
      "fields": [
        {"name": "max_body_bytes", "type": "integer", "unit": "bytes", "default": 1048576,
         "min": 1, "max": null, "rule": "between 1 and isize::MAX"}
      ]
    }
  ]
}
```

| Campo | Contenido | Orden |
| --- | --- | --- |
| `features` | Features de cargo activas de `fox-framework` | alfabético |
| `routes` | Método, patrón, `name`, si es una operación de `JsonApi` (`openapi`) y el `plugin` que la añadió | por ruta, luego método |
| `middleware` | Nombre de tipo Rust de cada función middleware, y su `plugin` | orden de ejecución |
| `plugins` | `App::plugins()`, el [snapshot de plugins](plugin-api.md), sin cambios; todo estado es `registered` | orden de registro |
| `health` | Rutas de los endpoints, y el nombre, `required`, `timeout_ms` y `plugin` de cada check | checks por nombre |
| `openapi` | La ruta que sirve el documento OpenAPI, o `null` | |
| `telemetry` | Si hay un hook de telemetría propio y observabilidad de transporte | |
| `config` | Esquema de `ServerConfig` y, con `health`, de `HealthConfig` | orden de declaración |

El enrutado no depende del orden de registro, así que las rutas se ordenan;
la misma app siempre da una salida idéntica byte a byte.

- **Nombres de ruta.** Las rutas de `JsonApi` se nombran por su id de
  operación. Las que monta Fox se llaman `fox.health.liveness`,
  `fox.health.readiness` y `fox.openapi`. Las demás no tienen nombre.
- **OpenAPI.** `JsonApi::mount_with_openapi(app, path, title, version)`
  monta las operaciones y sirve `JsonApi::document` en `GET path`; esa ruta
  es la que informa `openapi`. Un documento servido por una ruta propia es
  una ruta normal: Fox no puede saber qué devuelve.
- **Nombres de middleware**: son nombres de tipo Rust, como
  `fox_framework::middleware::security_headers` o
  `my_app::main::{{closure}}`. Son estables para una versión del compilador,
  no entre versiones: úsalos para leer el orden, no como identificadores.

## Sin valores, sin secretos

La descripción es solo estructura. `config` es el esquema estático de Fox
(nombres de campo, tipos, unidades, valores por defecto de Fox y límites),
idéntico para toda app; nunca contiene los valores con los que se construyó
tu app, como su dirección de escucha. Handlers, health checks y plugins nunca
se llaman, y la configuración de los plugins no se lee. Un test planta un
secreto en la configuración de un plugin, un handler y un health check,
además de valores de configuración inusuales, y comprueba que ninguno
aparece.

Aparecen los valores por defecto de Fox (`127.0.0.1:3000` para
`listen_addr`, por ejemplo) porque son parte del framework, no de la app.

## Límites

- Hay que compilar la app, y el código de `main` anterior a
  `maybe_describe` se ejecuta.
- La descripción cubre lo que Fox conoce: no lista los campos de tus propios
  tipos de configuración, ni los cuerpos que aceptan las rutas (usa el
  documento OpenAPI para las rutas de `JsonApi`), ni servicios fuera de los
  plugins.
- `fox inspect` ejecuta un binario de un paquete; los workspaces con varias
  apps se inspeccionan un `--bin` (o directorio) cada vez.

La referencia de la API documenta `fox_framework::inspect`, `App::describe` y
`JsonApi::mount_with_openapi`.
