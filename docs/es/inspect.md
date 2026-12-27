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
fox inspect path/to/app --json -- --offline -p api
```

## Cómo funciona

Un CLI no puede ver por sí solo las rutas de un programa Rust compilado, y
ejecutar el servidor de la aplicación para preguntárselas no sería seguro.
Por eso el proyecto tiene un **target de descripción** dedicado que nunca
sirve:

1. La app se construye en una función, `pub fn app(config: ServerConfig)`
   en `src/lib.rs`. `src/main.rs` la llama y hace bind del resultado.
2. `examples/fox-describe.rs` llama a la misma función e imprime
   `fox_framework::inspect::describe_json(&app)`, una línea de JSON de la
   función pura `App::describe()`. Nunca hace bind, no arranca plugins, no
   ejecuta health checks ni conecta nada.
3. `fox inspect` encuentra ese target con `cargo metadata`, lo compila con
   `cargo build --example fox-describe`, lo ejecuta y lee la última línea de
   stdout que sea una descripción de app (un objeto JSON con
   `"kind": "fox.app"`, un `format_version` y un `fox_version`), así que las
   líneas de log antes o después de ella, incluido otro JSON de Fox como un
   snapshot de plugins registrado en el log, no la rompen.

Los proyectos creados con `fox new` tienen esta estructura:

```text
src/lib.rs                pub fn app(config: ServerConfig) -> Result<App, ...>
src/main.rs               lee FOX_ADDR, llama a app(config), hace bind y sirve
examples/fox-describe.rs  llama a app(ServerConfig::default()), imprime la descripción
```

El target de descripción es este archivo, con el nombre de tu biblioteca:

```rust,ignore
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = my_app::app(fox_framework::ServerConfig::default())?;
    println!("{}", fox_framework::inspect::describe_json(&app));
    Ok(())
}
```

Mantén `app` sin efectos secundarios (sin conexiones, sin leer el entorno):
conecta en el `start` de un plugin o después de `bind`. El target de
descripción pasa `ServerConfig::default()`; los valores de configuración
nunca llegan a la descripción de todos modos.

`fox inspect` busca un target llamado `fox-describe` en el paquete
seleccionado (el `-p` del usuario, el paquete del directorio, o todos los
miembros de un workspace virtual). Prefiere un ejemplo a un binario con ese
nombre, porque los ejemplos nunca se instalan ni se despliegan.

### Por qué este mecanismo

- La descripción de la propia app es exacta: una lectura estática del
  código perdería rutas añadidas por plugins, bucles o funciones auxiliares.
- El target de descripción construye la app con la misma función que
  `main`, así que lo que se describe es lo que se sirve.
- El camino seguro por defecto nunca ejecuta el servidor: no hay un flag
  que un proceso de producción pueda recibir por error, ni un análisis del
  código que pueda equivocarse.

## Opciones y fallos

- `<directory>` es por defecto el directorio actual, que debe contener
  `Cargo.toml`.
- `--timeout <seconds>` acota la ejecución del target de descripción (30
  por defecto, como mucho 3600).
- `--build-timeout <seconds>` acota `cargo build` (600 por defecto, como
  mucho 86400); un build más lento se detiene y el error nombra esta opción.
- Los argumentos tras `--` van a `cargo build` sin modificar, por ejemplo
  `--offline`, `--release`, `--features ...` o `-p <package>` en un
  workspace (`-p name`, `-pname`, `--package=name`, `name@version` y
  patrones como `-p 'svc-*'` funcionan; un `-p` que no coincide con ningún
  paquete es un error que lista los paquetes). Si no das `-p`,
  `fox inspect` añade `-p` con el id de paquete que da `cargo metadata`
  para el paquete que encontró (así nunca se refiere a una dependencia con
  el mismo nombre), también
  para un target nombrado con `--example` o `--bin`, así que se compila un
  paquete fuera de los `default-members` de un workspace virtual; si varios
  paquetes tienen un target con ese nombre, pide `-p`. Dos excepciones: `--manifest-path` y `--message-format` los
  pone el propio `fox inspect` y se rechazan tras `--`; pasa el directorio
  del proyecto como `fox inspect <directory>`.
- `-- --example <name>` ejecuta otro ejemplo en lugar de `fox-describe`.
- `--assume-opt-in -- --bin <name>` ejecuta un binario que imprime la
  descripción al arrancar sin argumentos. Cuando ha impreso una línea de
  descripción tiene 1 segundo para terminar, o menos si antes llega
  `--timeout`; si sigue corriendo (se puso a servir), se detiene junto con todo proceso que haya lanzado y se usa la
  descripción. El riesgo: si sirve sin imprimir una descripción, corre
  hasta que pase `--timeout`; entonces se detiene junto con todo proceso
  que haya lanzado. Lo mismo vale para un ejemplo que sigue corriendo tras
  imprimir su descripción. `--bin` sin `--assume-opt-in` se rechaza antes
  de compilar nada.
- `cargo` se toma de la variable `CARGO` que cargo define para sus
  subprocesos, o si no del `PATH`.

Todo fallo sale con estado 1 y explica qué hacer:

- Sin un target `fox-describe` (y sin `--example` ni
  `--assume-opt-in -- --bin`), `fox inspect` se detiene **antes de compilar
  o ejecutar nada** e imprime el archivo de ejemplo de cinco líneas que hay
  que añadir.
- En Unix el target de descripción corre en su propio grupo de procesos.
  Si falla o no termina dentro del timeout, se detiene el grupo entero,
  incluido cualquier proceso que haya lanzado y que aún tenga abierta su
  salida; tras una salida correcta, lo que haya lanzado se deja en paz.
  SIGINT (Ctrl-C), SIGTERM, SIGHUP (se cerró la terminal) o SIGQUIT sobre
  `fox inspect` también detienen ese grupo, lleguen cuando lleguen durante
  el comando (Ctrl-C en Windows), también mientras espera el resto de la
  salida de un target que ya terminó o a que cargo salga tras SIGTERM; una
  señal después de la última ejecución hace que `fox inspect` falle sin
  imprimir la descripción. `cargo metadata` y `cargo build` también
  corren en su propio grupo de procesos, pero solo se detiene ante un
  timeout o una de esas señales: SIGTERM a todo el grupo (cargo no reenvía
  SIGTERM a rustc ni a los build scripts) y SIGKILL cuando solo quedan
  procesos terminados o pasan 3 segundos (Linux lo comprueba en `/proc`; en
  otros sistemas la espera dura los 3 segundos; en Windows se mata cargo).
  Si cargo termina por sí solo no se detiene nada, así que los procesos
  auxiliares que deja un build (un servidor `sccache`, por ejemplo) siguen
  corriendo; tras un timeout o una señal también se detienen, y `sccache`
  vuelve a arrancar cuando hace falta.
- En ese grupo en segundo plano, un proceso que lee la terminal (una
  petición de credenciales de git para una dependencia privada, por
  ejemplo) queda detenido por el sistema en vez de preguntar. `fox inspect`
  pone `GIT_TERMINAL_PROMPT=0` para cargo salvo que lo hayas definido, y si
  el build se detiene igualmente falla en el acto con "the build stopped
  waiting for terminal input": ejecuta `cargo build` una vez en el
  directorio y vuelve a intentarlo. Linux ve cualquier proceso detenido del
  grupo; en otros sistemas solo el propio cargo, y un proceso auxiliar
  detenido aparece como un timeout. Una
  señal que `fox inspect` recibió ignorada al arrancar sigue ignorada, así
  que `nohup fox inspect` sobrevive al cierre de la terminal y un trabajo en
  segundo plano ignora Ctrl-C. Linux lo lee de `/proc/self/status`; otros
  sistemas Unix no ofrecen una forma segura de consultarlo, así que allí
  `fox inspect` atiende las cuatro señales incluso bajo `nohup`. El grupo se señala desde
  el propio proceso, y solo mientras su líder no ha sido recogido (reaped),
  así que su id aún no puede pertenecer a otro grupo. Si no se puede señalar
  el grupo, o en plataformas sin grupos de procesos, solo se detiene el
  target y `fox inspect` imprime un aviso que lo dice. SIGKILL no se puede
  capturar: si `fox inspect` muere así, el target sigue corriendo.
  `PR_SET_PDEATHSIG` de Linux lo evitaría, pero activarlo en el hijo
  requiere código `unsafe`, que el CLI prohíbe.
- La salida se lee a medida que llega. Un proceso que el target lanzó fuera
  de su grupo de procesos (un daemon con `setsid`, por ejemplo) puede
  mantener stdout abierto después de que el target termine; `fox inspect`
  conserva lo leído en 5 segundos y, si no contiene una descripción, dice
  que la salida quedó cortada.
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
  "kind": "fox.app",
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
| `kind` | Siempre `fox.app`: distingue una descripción de app de otro JSON de Fox con `format_version` | |
| `features` | Features de cargo activas de `fox-framework` | alfabético |
| `routes` | Método, patrón, `name`, si está en el documento OpenAPI servido (`openapi`: una operación de `JsonApi` montada con `mount_with_openapi`) y el `plugin` que la añadió | por ruta, luego método |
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

- Hay que compilar el target de descripción, y ejecuta lo que haga `app`;
  mantén `app` sin efectos secundarios.
- La descripción cubre lo que Fox conoce: no lista los campos de tus propios
  tipos de configuración, ni los cuerpos que aceptan las rutas (usa el
  documento OpenAPI para las rutas de `JsonApi`), ni servicios fuera de los
  plugins.
- `fox inspect` ejecuta un target de un paquete; los workspaces con varias
  apps se inspeccionan un `-p` (o directorio) cada vez.

La referencia de la API documenta `fox_framework::inspect` (`describe_json`),
`App::describe` y
`JsonApi::mount_with_openapi`.
