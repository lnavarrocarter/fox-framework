# MCP: herramientas de Fox para agentes de código

[Guía](index.md) | [English](../en/mcp.md)

`fox mcp` es un servidor del [Model Context Protocol](https://modelcontextprotocol.io)
sobre stdio ([#146](https://github.com/lnavarrocarter/fox-framework/issues/146)).
Da a un agente de código cinco herramientas para un proyecto: `fox_check`,
`fox_inspect`, `fox_gen_plan`, y una búsqueda y un lector sobre las guías de
Fox incluidas en el binario `fox`, para que el agente compruebe su trabajo,
planifique código generado y lea la documentación de la versión exacta de
Fox con la que construye. Estado: **experimental**. Ninguna herramienta
escribe archivos.

```sh
cargo install --path . --locked --features mcp
fox mcp --root path/to/app
```

## Instalación

El servidor está detrás de la feature de cargo `mcp`, que no viene por
defecto, así que quien usa la biblioteca nunca lo compila. `mcp` incluye
`site`, así que `fox_check` revisa los archivos `fox.site.json`. Desde una
copia de Fox:

```sh
cargo install --path . --locked --features mcp
```

Un `fox` compilado sin la feature responde a `fox mcp` con un mensaje que
dice cómo instalarla, y termina con estado 2. El protocolo lo maneja
[`rmcp`](https://crates.io/crates/rmcp), el SDK oficial de Rust, compilado
solo con su servidor stdio: sin transporte HTTP, sin TLS y sin cliente.

## Conectar un cliente

`fox mcp [--root <dir>]` sirve una raíz de proyecto: `<dir>`, o el
directorio en que el cliente lo inicia. La raíz se resuelve una vez, con
todos sus enlaces simbólicos, al iniciar el servidor. Stdout lleva solo
mensajes del protocolo; los logs van a stderr.

### Claude Code

```sh
claude mcp add fox -- fox mcp --root /path/to/app
```

O, para compartirlo con todos los que trabajan en el proyecto, un
`.mcp.json` en la raíz del proyecto:

```json
{
  "mcpServers": {
    "fox": {
      "command": "fox",
      "args": ["mcp", "--root", "."]
    }
  }
}
```

Un `--root` relativo se resuelve contra el directorio en que el cliente
inicia el servidor. Si tu cliente inicia los servidores en otro lugar, usa
una ruta absoluta.

### Otros clientes

Cualquier cliente que hable MCP sobre stdio puede iniciarlo: el comando es
`fox` y los argumentos `mcp --root <dir>`. La versión del protocolo la
negocia `rmcp`; las pruebas usan el saludo `2025-11-25`. Las
`instructions` del servidor le dicen al agente cuándo usar cada herramienta.

## Herramientas

| Herramienta | Qué hace | Anotaciones |
| --- | --- | --- |
| `fox_check` | El informe de `fox check --json` para una ruta | solo lectura, idempotente, mundo cerrado |
| `fox_inspect` | La descripción de la app de `fox inspect --json` | **no es de solo lectura**, no destructiva, mundo cerrado |
| `fox_gen_plan` | La simulación de `fox gen --json`: archivos, diffs y contenidos | solo lectura, idempotente, mundo cerrado |
| `fox_docs_search` | Busca en las guías incluidas | solo lectura, idempotente, mundo cerrado |
| `fox_docs_read` | Lee una guía o una sección | solo lectura, idempotente, mundo cerrado |

Cada herramienta tiene un esquema de entrada con límites que rechaza campos
desconocidos (`additionalProperties: false`), y un esquema de salida para
su resultado estructurado. Un resultado exitoso tiene dos bloques de
texto, para los clientes que leen solo `content`: el resultado estructurado
como JSON, completo, y luego un breve resumen. Donde un resultado se corta
(`fox_docs_read`), ambas formas lo dicen.

### `fox_check {path?}`

Revisa un directorio, un `fox.site.json` o un archivo `.fox` (por defecto:
la raíz) y devuelve el informe de [`fox check --json`](diagnostics.md):
cada problema con su código estable, archivo, línea, columna y pista.
Encontrar errores es una llamada exitosa; lee `summary.errors`. Nunca
compila ni ejecuta código. Para una ruta `.fox`, la búsqueda del
`fox.site.json` que la referencia se detiene en la raíz, así que no se lee
nada por encima de ella.

### `fox_inspect {path?, timeout_seconds?, build_timeout_seconds?}`

Devuelve la descripción de [`fox inspect --json`](inspect.md) del proyecto
en `path` (por defecto: la raíz): rutas, middleware, plugins, health
checks, ruta de OpenAPI, features y esquema de configuración, nunca valores
de configuración. **No es de solo lectura**: compila el proyecto con cargo,
que escribe `target/` y puede descargar dependencias, y ejecuta el propio
`examples/fox-describe.rs` del proyecto. Sus anotaciones lo dicen, así que
un cliente que pregunta antes de cada llamada que no es de solo lectura
pregunta aquí.

- Solo se ejecuta el target `fox-describe`. La herramienta no permite pasar
  argumentos a cargo ni ejecutar otro binario.
- `timeout_seconds` (1 a 3600, por defecto 30) limita la ejecución del
  describe y `build_timeout_seconds` (1 a 86400, por defecto 600) la
  compilación. Al vencer, el proceso se detiene junto con todos los
  procesos que inició, como hace `fox inspect`.
- Cuando el cliente cancela la llamada (`notifications/cancelled`), o el
  servidor recibe SIGINT, SIGTERM o SIGHUP o se cierra su stdin, la
  compilación o la ejecución se detiene igual, y el servidor sigue
  respondiendo mientras tanto.
- Las llamadas se ejecutan de a una; una segunda espera a la primera.
- Su esquema de salida exige solo lo que toda versión de fox-framework
  imprime en `format_version` 1 (`format_version`, `kind`, `fox_version`, y
  `routes` con `method` y `path`) y deja abierto el resto, porque la app
  puede estar compilada con otra versión de Fox que el `fox` que la sirve.
  El contrato completo de esta versión sigue en
  `docs/contracts/app-description-v1.schema.json`. Una descripción sin ese
  núcleo es un error `invalid_description`.

### `fox_gen_plan {generator, name, method?, path?, depends_on?, timeout_ms?, force?, project?}`

Devuelve el plan de [`fox gen`](generators.md) para el proyecto en `project`
(por defecto, la raíz), el mismo JSON que `fox gen <generator> <name> --json`
sin `--write` (`docs/contracts/gen-plan-v1.schema.json`): cada archivo que
crearía o cambiaría, con un diff unificado y el contenido nuevo completo, el
`command` que lo aplica, lo que registra en la app y los `next_steps` que lo
verifican. Nunca escribe, compila ni ejecuta nada.

- `generator` es `route`, `plugin` o `adapter`. `method` vale para rutas,
  `path` para rutas y plugins, `depends_on` para plugins y `timeout_ms` para
  adapters; cualquier otra combinación es `invalid_arguments`.
- Un plan rechazado (un nombre inválido, una ruta ya registrada, un módulo
  que existe sin `force`, un marcador que falta...) es una llamada correcta
  sin archivos y con diagnósticos `FOX-G`, cada uno con su pista, igual que
  `fox_check` informa de errores. Lee `diagnostics`.
- Para aplicar un plan, ejecuta su `command` con `--write` en el proyecto:
  `fox gen` comprueba otra vez que cada archivo está como se planificó y los
  escribe todos o ninguno. Un agente también puede aplicar el `content` de
  cada archivo con sus propias herramientas.

### `fox_docs_search {query, lang?, limit?}`

Busca en las guías incluidas en el binario (`lang` `en`, por defecto, o
`es`) y devuelve hasta `limit` secciones (1 a 20, por defecto 5), cada una
con el nombre de la guía, el título y el ancla de la sección, un fragmento
y un puntaje. Coinciden palabras completas y prefijos de palabras, sin
distinguir mayúsculas. Primero van las secciones con más palabras de la
consulta, y luego los títulos pesan más que el texto; los empates conservan
el orden de las guías, así que la misma consulta da siempre el mismo
resultado.

### Estado de las guías

Cada resultado de la búsqueda y cada resultado de `fox_docs_read` lleva el
`status` y el `notice` de la guía. El estado viene del catálogo revisado
`website/llms.json`, la fuente de `llms.txt`: `available`, `experimental`,
`design`, `planned` o `reference` para una guía listada, `unlisted` para una
guía interna que el catálogo deja fuera. Una prueba falla si la tabla incluida
en `fox` y el catálogo difieren.

El estado dice qué tipo de documento es una guía, no que todo lo que describe
esté construido. Un `notice` no nulo significa que la guía puede describir
cosas que esta versión de fox no tiene:

| Guía | `notice` |
| --- | --- |
| Marcada `"full": false` en el catálogo (solo se permite en una guía `design`; hoy el [ADR de islas](islands.md)) | `Design, not implemented in this fox version` |
| Cualquier otra guía `design` o `planned`, como el [ADR de plugins](plugins.md) | `Design document: parts may not be built yet; check with fox check or fox inspect before relying on it` |
| `available`, `experimental`, `reference` o `unlisted` | `null` |

El resumen de la búsqueda muestra el aviso junto a la guía. Una lectura de una
guía con aviso, entera o de una sección, empieza su `text` (y el resumen) con
una línea `> <notice>. (Guide "<name>", status <status>.)` y una línea en
blanco, dentro del mismo límite de 24 000 bytes. Ninguna guía es una garantía:
verifica el código escrito a partir de cualquiera de ellas con `fox_check` y
el compilador, y con `fox_inspect` para la app tal como se construye.

```json
{"guide": "islands", "status": "design", "notice": "Design, not implemented in this fox version", "section": "5. Hydration and DOM updates"}
{"guide": "plugins", "status": "design", "notice": "Design document: parts may not be built yet; check with fox check or fox inspect before relying on it", "section": "Implementation plan"}
{"guide": "inspect", "status": "experimental", "notice": null, "section": "How it works"}
```

### `fox_docs_read {guide, lang?, section?}`

Devuelve una guía en Markdown, o una sección con sus subsecciones (por
título o ancla, como los devuelve la búsqueda). El texto de más de 24 000
bytes se corta al final de una línea y se marca `truncated: true`, con una
nota; el resultado lista los títulos de la guía para leer el resto por
secciones. Una guía o sección desconocida es un error que lista los nombres
válidos.

## Seguridad y confinamiento

- Cada argumento de ruta se resuelve contra la raíz y se canoniza. Una ruta
  con `..`, una ruta absoluta fuera de la raíz y un enlace simbólico que
  sale de ella se rechazan con `path_outside_root`.
- Una ruta se revisa tal como se da, sin seguir enlaces, como hace
  `fox check`; solo su forma totalmente resuelta decide si está dentro de
  la raíz.
- `fox_check`, `fox_docs_search` y `fox_docs_read` no leen nada fuera de la
  raíz, aparte de las guías compiladas en el binario.
- `fox_inspect` no está confinado a la raíz. Solo su `path` lo está.
  Ejecuta cargo, y cargo trabaja como siempre: lee `Cargo.toml` y
  `.cargo/config.toml` en los directorios por encima del proyecto (la raíz
  de un workspace o una configuración ahí pueden fijar un `rustc-wrapper`,
  el directorio de targets o variables de entorno), su propia configuración
  y registro (`CARGO_HOME`), y escribe el directorio de targets (`target/`,
  o `CARGO_TARGET_DIR`). Los build scripts, las macros procedurales y
  `examples/fox-describe.rs` son código del propio proyecto y se ejecutan
  con el entorno del servidor y tus permisos; el target describe se ejecuta
  con stdin cerrado y su salida capturada, y se detiene como se explicó
  arriba. Ejecuta `fox mcp` solo en proyectos cuyo código compilarías tú
  mismo.
- Ninguna herramienta escribe ni edita archivos. `fox_gen_plan` lee el
  `Cargo.toml` y `src/` del proyecto dentro de la raíz, sin seguir enlaces,
  y devuelve el plan; escribirlo queda para `fox gen --write`, que el
  cliente del agente ejecuta (y pregunta antes) como cualquier otro comando,
  así que el servidor no necesita un interruptor de escritura.

## Errores

Una llamada fallida es un resultado de herramienta con `isError: true` y un
bloque de texto `error[<code>]: <message>`, donde el mensaje dice qué
cambiar. Un nombre de herramienta desconocido es un error JSON-RPC
(`-32602`) que lista las herramientas.

| Código | Significado |
| --- | --- |
| `invalid_arguments` | Un campo desconocido, un tipo equivocado o un valor fuera de límites |
| `path_outside_root` | `..`, una ruta absoluta fuera de la raíz, o un enlace que sale de ella |
| `path_not_found` | La ruta no existe dentro de la raíz |
| `cannot_check` | La ruta no es un directorio, un `fox.site.json` ni un archivo `.fox` |
| `unknown_guide`, `unknown_section` | La guía o la sección no existe; el mensaje lista las válidas |
| `not_a_project`, `no_describe_target` | No hay `Cargo.toml`, o no hay ejemplo ni binario `fox-describe` |
| `build_failed`, `build_timeout` | `cargo build` falló o superó `build_timeout_seconds` |
| `describe_failed`, `describe_timeout`, `no_description` | El target describe falló, superó `timeout_seconds` o no imprimió una descripción |
| `invalid_description` | A la descripción le falta el núcleo que toda descripción `format_version` 1 tiene |
| `cancelled`, `interrupted` | La llamada se canceló, o el servidor se está cerrando |
| `ambiguous_target`, `cargo_metadata_failed`, `terminal_input`, `unsupported_format_version`, `io` | Los demás fallos de `fox inspect`; el mensaje dice qué hacer |

Los diagnósticos dentro de un informe de `fox_check` conservan sus propios
códigos estables (`FOX-T0063`...), listados en [Diagnósticos](diagnostics.md).
