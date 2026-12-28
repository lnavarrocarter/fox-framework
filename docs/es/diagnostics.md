# Diagnósticos: códigos estables y `fox check`

[Guías](index.md) | [English](../en/diagnostics.md)

Experimental, implementado en [#145](https://github.com/lnavarrocarter/fox-framework/issues/145).
Los códigos y el formato JSON (`format_version` 1) están pensados para ser
estables; el conjunto de comprobaciones de `fox check` irá creciendo.

Un error de Fox debe decirle a una persona o a un modelo qué está mal, dónde y
cómo corregirlo, en una forma que un programa pueda leer. Cada fallo que Fox
sabe explicar tiene un código estable como `FOX-T0063`, con un título, una
explicación y una pista de corrección en un único catálogo, y
`fox check --json` informa los problemas de un proyecto con esos códigos, un
archivo, un rango línea/columna y la pista.

## Códigos

Un código es `FOX-`, una letra para el área y cuatro dígitos:

| Prefijo | Área | Proviene de |
| --- | --- | --- |
| `FOX-T` | Plantillas | el compilador `.fox`, la validación de datos y el render |
| `FOX-C` | Configuración | la validación de configuración del núcleo (`ConfigError`) |
| `FOX-K` | Contratos | archivos del proyecto: `fox.site.json`, datos y bindings de página |
| `FOX-P` | Proyecto | el propio `fox check`: lo que no pudo comprobar |
| `FOX-G` | Generadores | `fox gen`: un nombre, opción o proyecto que rechaza ([generadores](generators.md)) |

Por qué esta forma: el prefijo `FOX-` hace que los códigos no se confundan en
logs y búsquedas con los de rustc u otras herramientas; la letra del área dice
qué subsistema mirar sin buscar nada (`K` de contratos, porque `C` es
configuración); cuatro dígitos dejan crecer cada área sin cambiar el ancho.

Reglas, comprobadas por tests:

- Los códigos se numeran en orden dentro de su área y nunca se renumeran.
- Un código nunca se reutiliza con otro significado. Uno que ya no se emite
  sigue en el catálogo como reservado. `docs/contracts/diagnostic-codes.tsv`
  es un registro solo de anexado de cada código y de lo que traduce.
- Cada código tiene título, explicación y pista, y un test que lo provoca
  mediante la API pública y comprueba su código, su rango y su pista. Unos
  pocos códigos son guardas internas que la API pública no alcanza; el test
  las enumera con su motivo.
- `xxx0001` en las áreas de plantillas, configuración y contratos es el
  código de reserva para un fallo que aún no tiene código. Verlo es un error
  del catálogo de Fox.

Los tipos de error existentes conservan sus campos; los códigos son un
añadido. `template::Diagnostic::code` sigue siendo el tipo interno del motor
(`unsupported_html_element`), y cada tipo de error gana accesores:

```rust
use fox_framework::template::{EngineBuilder, Field, Record, Type};
use std::sync::Arc;

let engine = EngineBuilder::new("Page")
    .record("Page", Record::new([("title", Field::required(Type::String))])?)?
    .build()?;
let error = Arc::new(engine).compile("<p>$titel</p>").err().unwrap();
assert_eq!(error.code, "unknown_interpolation");
assert_eq!(error.fox_code(), "FOX-T0063");
println!("{}", error.hint());
```

`ConfigError::fox_code()` y `hint()`, `BundleDiagnostic::fox_code()` y
`site::SiteError::fox_code()` funcionan igual, y `catalogue_entry()` devuelve
la entrada completa. `diagnostics::catalogue()` lista todos los códigos y
`diagnostics::lookup("FOX-T0063")` encuentra uno.

## Formato JSON

`fox check --json` imprime un único informe:

```json
{
  "format_version": 1,
  "checks": [
    {"name": "site-manifests", "files": 4},
    {"name": "templates", "files": 2}
  ],
  "summary": {"errors": 1, "warnings": 0, "infos": 0},
  "diagnostics": [
    {
      "code": "FOX-T0063",
      "severity": "error",
      "message": "Interpolation names an undeclared input: `$titel`",
      "hint": "Declare `Input::name: type ...;` in this module, pass it as a prop, or fix the spelling.",
      "file": "site/page.fox",
      "span": {"line": 5, "column": 17, "end_line": 5, "end_column": 23},
      "source": "template"
    }
  ]
}
```

- `code`, `hint` y `source` vienen del catálogo; `message` describe este
  caso. Los mensajes de plantillas citan el fuente culpable cuando es corto;
  nunca contienen datos de render ni secretos. Los textos del catálogo están
  en inglés: son parte del contrato legible por máquinas.
- `severity` es `error`, `warning` o `info`. Solo los errores hacen fallar la
  comprobación.
- `file` es relativo al directorio comprobado, con separadores `/`.
- `span` empieza en 1. Las columnas cuentan caracteres Unicode y el final es
  exclusivo. Es `null` cuando no hay posición, por ejemplo en un archivo de
  datos de página o en un error de configuración.
- `source` es `template`, `config`, `contract` o `project`.
- `checks` nombra lo que se ejecutó y cuántos archivos leyó, para que un
  informe limpio diga qué cubre.
- `format_version` solo cambia si se elimina un campo o cambia su
  significado; dentro de la versión 1 se pueden añadir campos.

Los tipos Rust son `diagnostics::Report` y `diagnostics::Diagnostic`, con
soporte `serde`, y `Diagnostic::from_template` o `from_config` convierten un
error existente. Úsalos para leer el informe en tests o herramientas.

## `fox check`

```sh
fox check            # the current directory
fox check --json site
cargo run --features site --bin fox -- check --json .
```

Código de salida: `0` sin errores (se permiten avisos y notas), `1` con al
menos un error, `2` ante un error de uso, como una opción desconocida o una
ruta que no existe. La salida de texto da, para cada problema, el código, el
mensaje, `archivo:línea:columna` y la pista.

Qué comprueba hoy:

- Cada `fox.site.json` del árbol (omitiendo directorios ocultos, `target` y
  `node_modules`): el JSON y el esquema del manifiesto, con la línea y la
  columna del problema; sus registros y su tipo de datos; las plantillas de
  cada página, compiladas con los tipos del manifiesto y con rangos en el
  archivo correcto; los datos y bindings de cada página frente al tipo de
  datos, con el JSON Pointer de la primera discrepancia (los nombres de
  campo de los registros y los índices de array tal cual; una clave tomada
  de los datos, de un `map<…>` o un campo desconocido, se escribe `*`, así
  que `/emails/*` y nunca la clave misma); un render en memoria
  de cada página; y las reglas de publicación que aplica `fox site build`
  (rutas, assets y límites). No escribe nada. Las plantillas y los módulos
  de página que el manifiesto nombra pero ninguna página importa se compilan
  por separado, con los tipos del manifiesto.
- Cada archivo `.fox`: se compila si un manifiesto lo referencia. Si no, se
  lista como no comprobado (`FOX-P0001`, una nota), porque su tipo de datos y
  sus helpers se registran en código Rust que `fox check` no puede ver. Con
  una ruta `.fox`, `fox check` la comprueba mediante el `fox.site.json` más
  cercano en su directorio o por encima (hasta la raíz del repositorio, un
  directorio con `.git`, o la raíz del sistema de archivos) que la
  referencie. La ruta se usa tal cual, sin resolver enlaces, así que una
  plantilla enlazada falla como en `fox site build`. Informa todo el informe
  del manifiesto salvo los diagnósticos de plantillas que el archivo no
  importa (directamente o a través de otros módulos). Si errores del manifiesto detienen la comprobación antes de
  compilar el archivo, el archivo es un error (`FOX-P0009`). En un
  directorio como `site/pages`, cada plantilla que ningún `fox.site.json`
  de dentro cubre (aunque haya un sitio anidado debajo, como
  `site/pages/blog`) se comprueba igual mediante los manifiestos que tiene
  encima, así que
  `fox check site/pages` y `fox check site/pages/card.fox` informan los
  mismos errores.
- Los enlaces se siguen exactamente como los sigue `fox site build`. Un
  directorio enlazado dentro del proyecto se recorre una vez, en su ruta real
  (la build abre el directorio de un manifiesto a través de enlaces), así que
  los bucles terminan; los enlaces a `node_modules`, `target` o un directorio
  oculto se omiten en silencio como esos directorios
  (`public -> node_modules/pkg/dist` aprueba), salvo un enlace a directorio
  que apunta directamente a un directorio con un `fox.site.json`, cuyo sitio
  quedaría sin comprobar (`FOX-P0007`). Un enlace a archivo en uno de ellos
  es un aviso (`FOX-P0006`). Dentro de un sitio la build abre
  los archivos sin seguir enlaces, así que una plantilla o un archivo de
  datos enlazado es un error en ambos. Errores: un `fox.site.json` que es un
  enlace (`FOX-P0005`; la build lo rechaza), un enlace a directorio que sale
  del proyecto (`FOX-P0007`) y un recorrido cortado por los límites de tamaño
  (`FOX-P0004`). Un enlace a archivo roto, o que sale del proyecto, es un
  aviso (`FOX-P0006`). Los archivos sin comprobar nunca aprueban.
- Un directorio ilegible (`FOX-P0003`) es un error en cualquier parte del
  proyecto: un sitio bajo él no se comprobó, y lo no comprobado nunca
  aprueba. Ejecuta `fox check` en el directorio del sitio para dejarlo
  fuera. Un nombre que no es UTF-8 (`FOX-P0008`) es un error para un
  directorio, dentro del árbol de directorios de un sitio o con nombre de
  archivo `.fox` o de `fox.site.json`; solo un archivo en otro lugar es un
  aviso (`FOX-P0011`), así que un nombre Latin-1 ajeno no hace fallar un
  proyecto. `FOX-P0010` está reservado.

Qué no comprueba todavía:

- Código Rust: rutas, middleware, `ServerConfig`, configuración de
  adaptadores o plantillas compiladas con un `EngineBuilder` de tu
  aplicación. Los errores de configuración ahí siguen llevando códigos
  `FOX-C` cuando ocurren; llama a `diagnostics::Diagnostic::from_config` para
  informarlos en el mismo formato.
- Los crates adaptadores (`fox-sql`, `fox-redis`…) tienen sus propios enums de
  error, todavía sin códigos.
- Documentos OpenAPI y JSON Schemas exportados en tiempo de ejecución.

Comprobar manifiestos de sitio necesita la feature `site`. Instala la CLI con
ella: `cargo install --path . --locked --features site` (o ejecútala con
`cargo run --features site --bin fox -- check …`). Un `fox` compilado sin
`site` (las features por defecto) no puede comprobar un manifiesto, así que
informa cada uno como error (`FOX-P0002`, cuya pista da ese comando de
instalación) y termina con 1: un manifiesto sin comprobar nunca aprueba. Sus
plantillas se informan como no comprobadas, no como no referenciadas. CI
ejecuta este camino (`--test check_without_site`).

## Punto de extensión

`diagnostics::check_project_with(path, &[&check])` ejecuta las comprobaciones
incluidas y luego cada `diagnostics::Check`. Una comprobación recibe el
`Project` descubierto (su raíz, manifiestos y plantillas), añade diagnósticos
y devuelve cuántos archivos leyó; su nombre aparece en `checks`. Las
comprobaciones de aplicación de `fox inspect`
([#144](https://github.com/lnavarrocarter/fox-framework/issues/144)) están
pensadas para conectarse aquí, de modo que informen con los mismos códigos y
el mismo formato.

## Para agentes de código

Ejecuta `fox check --json` después de cambiar plantillas, manifiestos de
sitio o datos de página. Para cada diagnóstico, abre `file` en `span`, aplica
`hint` y vuelve a ejecutarlo hasta que `summary.errors` sea `0`. Busca un
código en el catálogo de abajo para ver la explicación completa. No analices
`message`; usa `code`.

## Catálogo

Generado desde `src/diagnostics/catalogue.rs` por la suite de tests; no lo
edites a mano. Está en inglés, como el JSON. "Maps from" es el tipo del motor,
el mensaje de `ConfigError` o el identificador del comprobador que el código
sustituye.

<!-- fox:diagnostic-catalogue:start -->
### Templates (`FOX-T`)

| Code | Maps from | Severity | Title | Explanation | Fix |
| --- | --- | --- | --- | --- | --- |
| `FOX-T0001` | `unclassified` | error | Unclassified template failure | The engine reported a kind that has no code in this catalogue. This is a gap in Fox, not in your project. | Read the message for the engine kind and report it at https://github.com/lnavarrocarter/fox-framework/issues so it gets a code. |
| `FOX-T0002` | `invalid_record_registration` | error | Invalid or duplicate record name | `EngineBuilder::record` (or a `records` entry in `fox.site.json`) used a name that is not an ASCII identifier or was already registered. | Use a unique name of ASCII letters, digits and `_` that does not start with a digit, such as `Page` or `Card`. |
| `FOX-T0003` | `invalid_helper_registration` | error | Invalid or duplicate helper registration | A helper name must be dot-separated ASCII identifiers, its version must not be empty, and a name can be registered only once, even across versions. | Give the helper a unique name such as `text.upper` and a non-empty version such as `"1"`. |
| `FOX-T0004` | `unknown_data_type` | error | Data type is not a registered record | The engine's `data` root names a record (the `EngineBuilder::new` argument or `data_type` in `fox.site.json`) that was never registered. | Register a record with exactly that name, or change the data type to an existing record. |
| `FOX-T0005` | `invalid_record_field` | error | Invalid or duplicate record field | A record field name is not an ASCII identifier or appears twice in the same record. | Rename the field to a unique identifier of ASCII letters, digits and `_`. |
| `FOX-T0006` | `recursive_record` | error | Record refers to itself | A record type contains itself directly or through other records. Fox types are finite trees, so recursive records are rejected. | Break the cycle: use a separate record for the nested level, or an array of a non-recursive record. |
| `FOX-T0007` | `unknown_type` | error | Unknown type name | A field, helper or declaration uses a named type that is not a registered record. | Register the record, or use a built-in type: `string`, `number`, `boolean`, `T[]`, `map<T>` or `T \| null`. |
| `FOX-T0008` | `invalid_depth_limit` | error | Invalid depth limit | `Limits::depth` must be between 1 and 128. | Set `depth` to a value from 1 to 128, or keep `Limits::default()`. |
| `FOX-T0009` | `syntax_error` | error | Syntax error | The declaration or expression does not follow the `.fox` grammar, for example a missing `;`, `=>` or closing parenthesis. | Compare the declaration with `Input::name: type = () => expression;` and close every string, parenthesis and brace. |
| `FOX-T0010` | `invalid_identifier` | error | Invalid identifier | Identifiers are case-sensitive ASCII: letters, digits and `_`, not starting with a digit. Accented letters and other Unicode are rejected. | Rename it with ASCII letters, digits and `_`, for example `titulo` instead of `título`. |
| `FOX-T0011` | `invalid_type` | error | Invalid type syntax | A type annotation could not be parsed. | Write a type as `string`, `number`, `boolean`, a record name, `T[]`, `map<T>` or `T \| null`. |
| `FOX-T0012` | `invalid_string` | error | Invalid string literal | A string literal is not closed or uses an escape JSON does not allow. Expression strings use JSON rules: double quotes only. | Close the string with `"` and use JSON escapes such as `\n`, `\"` and `\u00e9`. |
| `FOX-T0013` | `invalid_number` | error | Invalid number | A number literal or value is not a finite JSON number, for example `01`, `1.` or `+1`. | Write numbers as JSON does: no leading zeros, no leading `+`, digits after a decimal point. |
| `FOX-T0014` | `non_finite_number` | error | Number is not finite | A literal or a computed `+` overflowed to infinity. Fox numbers are finite binary64 values. | Use smaller numbers, or check the operands before adding them. |
| `FOX-T0015` | `invalid_literal` | error | Unsupported literal | Internal guard: a literal that is not a string, number, boolean or null reached type analysis. The parser does not produce one today. | Use a scalar literal here, or move the value into typed data. |
| `FOX-T0016` | `duplicate_input` | error | Input declared twice | Two `Input::` declarations in the same module use the same name. | Rename or delete one of the declarations. |
| `FOX-T0017` | `nonliteral_default` | error | Default value is not a literal | An `Input::` default after `=` must be a literal. Calculations need the arrow form. | Write `= "value"` for a default, or `= () => expression` for a computed input. |
| `FOX-T0018` | `optional_computed_input` | error | Computed input marked optional | A computed input (`= () => ...`) always has a value, so `?` is not allowed on it. | Remove the `?`. If the result can be absent, declare the type as `T \| null` and use `??`. |
| `FOX-T0019` | `expected_map_key` | error | Object key must be a string | Keys in an object literal (for example component `props`) must be JSON string literals. | Quote the key: `{"name": value}`. |
| `FOX-T0020` | `duplicate_map_key` | error | Object key repeated | The same key appears twice in one object literal. | Remove the duplicate key. |
| `FOX-T0021` | `unknown_input` | error | Unknown input | `inputs.name` refers to an input that is not declared in this module. Names are case-sensitive. | Declare it with `Input::name: type;` or fix the spelling. |
| `FOX-T0022` | `unknown_local` | error | Unknown local | `locals.name` refers to a name that no enclosing `<fox:each as="name">` binds. Components do not see their caller's locals. | Use the name from the enclosing `fox:each`, or pass the value to the component through `props`. |
| `FOX-T0023` | `unknown_helper` | error | Unknown helper | `helpers.name(...)` calls a helper that is not registered on the engine. Fox has no built-in helpers. | Register it with `EngineBuilder::helper`, or fix the name. |
| `FOX-T0024` | `unknown_record_field` | error | Unknown record field | An expression reads a field the record does not declare, or data has a key the record does not declare. Records are closed. | Fix the field name, or add the field to the record type. |
| `FOX-T0025` | `expected_input_member` | error | `inputs` used without a member | `inputs` is a namespace, not a value. | Read one input: `inputs.name`. |
| `FOX-T0026` | `expected_local_member` | error | `locals` used without a member | `locals` is a namespace, not a value. | Read one local: `locals.name`. |
| `FOX-T0027` | `arity_mismatch` | error | Wrong number of helper arguments | A helper call passes a different number of arguments than the helper's registered parameters. | Pass exactly the parameters the helper declares. |
| `FOX-T0028` | `argument_type_mismatch` | error | Helper argument has the wrong type | An argument's static type does not fit the helper parameter type. A value that may be missing does not fit a required parameter. | Pass a value of the parameter type; use `?? fallback` for optional values. |
| `FOX-T0029` | `addition_type_mismatch` | error | `+` operands do not match | `+` adds two numbers or joins two strings. It never converts between types. | Make both sides strings or both numbers; format numbers with a registered helper. |
| `FOX-T0030` | `result_type_mismatch` | error | Value does not fit the declared type | An input's default, computed result or component prop does not fit the declared type, including a possibly missing value for a non-optional type. | Change the expression or the declared type; use `?? fallback` or `T \| null` for values that may be absent. |
| `FOX-T0031` | `invalid_access_type` | error | Member or index access on the wrong type | `.field` needs a record and `[index]` needs an array or a map; the value here is another type. | Check the declared type of the value you read from. |
| `FOX-T0032` | `expected_array` | error | Value is not an array | `<fox:each items="...">` needs an array; this value is not one, or may be null or missing. | Point `items` at a required array (`T[]`), not an optional or nullable one. |
| `FOX-T0033` | `dependency_cycle` | error | Computed inputs depend on each other | Computed inputs form a cycle, even through a branch that would not run. | Make one of the inputs a literal default or external binding to break the cycle. |
| `FOX-T0034` | `invalid_module_id` | error | Invalid module ID | Module IDs are relative virtual paths ending in `.fox`, without `..`, `.` segments, escapes or absolute paths. | Use an ID like `components/card.fox`. |
| `FOX-T0035` | `unknown_module` | error | Unknown module | A `Use::` import or the entry names a module that is not in the bundle's sources. | Add the module to the sources (or to `templates` in `fox.site.json`), or fix the path. |
| `FOX-T0036` | `module_cycle` | error | Modules import each other | `Use::` imports form a cycle, even if a component is never rendered. | Remove one of the imports so the module graph is a tree. |
| `FOX-T0037` | `entry_requires_document` | error | Entry module is a fragment | The module a bundle starts from must be a complete document, not a `Fragment::`. | Use a document module as the page template, and import fragments from it. |
| `FOX-T0038` | `invalid_import` | error | Invalid `Use::` import | An import must be `Use::alias = "path.fox";` with an identifier alias and a plain string path, imported once. | Write `Use::card = "card.fox";` without escapes in the path. |
| `FOX-T0039` | `duplicate_fragment` | error | `Fragment::` declared twice | A module declares its fragment category once. | Keep one `Fragment::flow;` or `Fragment::phrasing;`. |
| `FOX-T0040` | `invalid_fragment_category` | error | Unknown fragment category | A fragment is `flow` (block content) or `phrasing` (inline content). | Write `Fragment::flow;` or `Fragment::phrasing;`. |
| `FOX-T0041` | `invalid_slot` | error | Invalid `Slot::` declaration | A slot is declared as `Slot::name: flow;`, `Slot::name: phrasing;` or optional with `Slot::name?: flow;`. | Use an identifier name and a `flow` or `phrasing` category. |
| `FOX-T0042` | `unknown_control` | error | Unknown `fox:` element | The only control elements are `fox:component`, `fox:fill`, `fox:slot`, `fox:each` and `fox:if`. | Use one of those, or remove the `fox:` prefix for plain HTML. |
| `FOX-T0043` | `invalid_control_syntax` | error | Malformed `fox:` element | A control element's tag is not well formed: attributes must be quoted and the tag must end with `>`. Self-closing controls are not allowed. | Write the control as `<fox:if test="...">...</fox:if>` with quoted attributes and an explicit closing tag. |
| `FOX-T0044` | `duplicate_control_attribute` | error | Control attribute repeated | An attribute appears twice on a `fox:` element. | Remove the duplicate attribute. |
| `FOX-T0045` | `invalid_control_attributes` | error | Wrong attributes on a `fox:` element | Each control takes exactly its attributes: `component` `name` and `props`, `fill` and `slot` `name`, `each` `items` and `as`, `if` `test`. | Add the missing attributes and remove any others. |
| `FOX-T0046` | `mismatched_control` | error | Closing tag does not match | A `</fox:...>` closes a different control than the one that is open. | Close controls in reverse order of opening. |
| `FOX-T0047` | `unclosed_control` | error | Control element never closed | A `<fox:...>` element has no matching closing tag. | Add the closing tag, such as `</fox:each>`. |
| `FOX-T0048` | `unexpected_control_close` | error | Closing tag without an opening tag | A `</fox:...>` appears where no control is open. | Remove it, or add the matching opening tag. |
| `FOX-T0049` | `unknown_component` | error | Unknown component | `<fox:component name="...">` names an alias that no `Use::` import in this module defines. | Import it first: `Use::card = "card.fox";`, then use `name="card"`. |
| `FOX-T0050` | `props_not_object` | error | `props` is not an object literal | A component's `props` must be an object literal such as `{"title": data.title}`. | Write `props='{"name": expression}'`, or `props='{}'` for none. |
| `FOX-T0051` | `unknown_binding` | error | Value for an undeclared input | Render bindings or component props set an input the module does not declare. | Remove the key, or declare the input in the target module. |
| `FOX-T0052` | `computed_override` | error | Value for a computed input | Computed inputs (`= () => ...`) cannot be overridden by bindings or props. | Remove the key, or make the input a literal default if callers should set it. |
| `FOX-T0053` | `missing_required` | error | Required input has no value | An input without `?` or a default got no binding or prop. This also applies to nullable types. | Pass a value for it, give it a default, or mark it optional with `?`. |
| `FOX-T0054` | `content_outside_fill` | error | Content outside `fox:fill` | Inside `<fox:component>`, only `<fox:fill>` elements and whitespace are allowed. | Wrap the content in `<fox:fill name="slot">...</fox:fill>`. |
| `FOX-T0055` | `fill_outside_component` | error | `fox:fill` outside a component | `<fox:fill>` is only valid as a direct child of `<fox:component>`. | Move it inside the component it fills. |
| `FOX-T0056` | `unknown_fill` | error | Fill for a slot the component does not declare | `<fox:fill name="...">` names a slot the component has no `Slot::` for. | Fix the slot name, or declare the slot in the component. |
| `FOX-T0057` | `duplicate_fill` | error | Slot filled twice | Two `<fox:fill>` elements in one component use the same slot name. | Merge them into one fill. |
| `FOX-T0058` | `missing_required_fill` | error | Required slot not filled | A component's required slot (declared without `?`) has no `<fox:fill>`, or the entry module itself declares a required slot. | Add `<fox:fill name="slot">`, or declare the slot optional with `Slot::name?: flow;`. |
| `FOX-T0059` | `unknown_slot` | error | Unknown slot | `<fox:slot name="...">` names a slot this module does not declare. | Declare it with `Slot::name: flow;`, or fix the name. |
| `FOX-T0060` | `slot_has_content` | error | `fox:slot` has content | A slot insertion point must be empty; callers provide its content with `fox:fill`. | Remove the content between `<fox:slot>` and `</fox:slot>`. |
| `FOX-T0061` | `multiple_slot_insertions` | error | Slot inserted more than once | Each slot can appear once in its module, even across `fox:if` branches. | Keep a single `<fox:slot>` for each slot name. |
| `FOX-T0062` | `shadowed_local` | error | Local name already in use | `<fox:each as="...">` reuses a name an enclosing `fox:each` already binds, or uses `locals`. | Choose a different `as` name. |
| `FOX-T0063` | `unknown_interpolation` | error | Interpolation names an undeclared input | `$name` in HTML must name an `Input::` declared in the same module. Components do not see their caller's inputs. | Declare `Input::name: type ...;` in this module, pass it as a prop, or fix the spelling. |
| `FOX-T0064` | `unsupported_legacy_interpolation` | error | Legacy `{{ }}` interpolation | Fox 2 does not support `{{name}}` interpolation; it is rejected rather than silently output. | Use `$name` with a declared input. |
| `FOX-T0065` | `unsupported_legacy_directive` | error | Legacy Fox 1 directive | `Exec::`, `<action>` and `<loading>` from Fox 1 are not executable in Fox 2 and are rejected. | Compute values in Rust or with computed inputs and registered helpers. |
| `FOX-T0066` | `unsupported_html_element` | error | Unsupported HTML element | Elements that run code, load plugins, rebase the document or would be restructured by the browser (such as `script`, `iframe`, `base`, or a `div` inside `select`) are rejected. | Remove the element; serve scripts as static assets and keep `select` children to `option` and `optgroup`. |
| `FOX-T0067` | `unsupported_interpolation_context` | error | Interpolation in an unsafe position | `$name` is allowed in text and in ordinary quoted attribute values, not in tag or attribute names, event handlers, `srcdoc`, comments, `script`/`style` or other attributes Fox cannot encode safely. | Move the value into element text or a supported quoted attribute. |
| `FOX-T0068` | `reserved_html_marker` | error | Reserved internal marker in source | The source contains text that Fox reserves for its own control markers (`fox-internal-…`), possibly written with character references. | Remove or rename that text. |
| `FOX-T0069` | `fragment_document_wrapper` | error | Fragment contains document tags | A `Fragment::` module cannot contain `<!DOCTYPE>`, `<html>`, `<head>` or `<body>`. | Remove the wrapper tags, or make the module a document by removing `Fragment::`. |
| `FOX-T0070` | `fragment_category_mismatch` | error | Block content in an inline position | A `flow` fragment or slot is used where only phrasing (inline) content is allowed, for example inside `<p>`. | Declare the component `Fragment::phrasing;` with inline content only, or move it to a block container. |
| `FOX-T0071` | `document_component_context` | error | Document component in the wrong place | A component that is a whole document can only be the direct child of the entry document's root. | Make the component a `Fragment::`, or render it as its own page. |
| `FOX-T0072` | `nested_interactive_content` | error | Interactive content nested in interactive content | A link, button or form would end up inside another link, button or form, which browsers restructure. | Move the inner element outside the outer one. |
| `FOX-T0073` | `invalid_control_context` | error | `fox:` element in an unsupported parent | Control elements must sit in ordinary flow containers, not in tables, `select`, foreign content such as SVG, or elements the parser restructures. | Wrap the control in a container such as `div`, `section` or `li`. |
| `FOX-T0074` | `invalid_control_marker` | error | Internal control marker out of place | Internal guard: a control's internal marker was lost or moved by HTML parsing. More specific errors are reported first today. | Close every HTML element properly around the `fox:` element. |
| `FOX-T0075` | `invalid_html_tree` | error | HTML that the parser would restructure | Internal guard: building the HTML tree would have created a cycle or reparented the document. The HTML parser does not produce such trees today. | Fix the nesting so that every element is closed inside its parent. |
| `FOX-T0076` | `bindings_not_object` | error | Bindings are not a JSON object | Render bindings must be a JSON object keyed by input name. | Pass `{}` or an object such as `{"title": "Fox"}`. |
| `FOX-T0077` | `type_mismatch` | error | Value has the wrong type | A data or binding value does not match its declared type. | Change the value to the declared type, or change the type. |
| `FOX-T0078` | `missing_record_field` | error | Required record field missing in data | Data for a record omits a field that is not optional. | Add the field to the data, or declare it optional. |
| `FOX-T0079` | `unresolved_input` | error | Input read before it has a value | Render-time guard: an expression read an input that was not resolved. Static analysis orders computed inputs so this does not happen today. | Check the dependency order of computed inputs, and report it if it persists. |
| `FOX-T0080` | `missing_result` | error | Expression produced no value | Render-time guard: a computed input or prop evaluated to missing where a value is required. Static analysis reports `FOX-T0030` first. | Add `?? fallback` to the expression. |
| `FOX-T0081` | `missing_access` | error | Member read on a missing value | Render-time guard: `.field` or `[index]` was applied to a missing value. Static analysis reports `FOX-T0031` first. | Add `?? fallback` before reading members of optional values. |
| `FOX-T0082` | `missing_index` | error | Index is missing | Render-time guard: an index expression evaluated to missing. Static analysis reports `FOX-T0031` first. | Make the index a required value, or provide a fallback. |
| `FOX-T0083` | `invalid_access` | error | Member read on a non-record value | Render-time guard: `.field` was applied to a value that is not an object. Static analysis rejects such access first. | Check that the data matches the declared record type. |
| `FOX-T0084` | `invalid_index` | error | Invalid array index | An array index must be a non-negative integer that fits the platform. | Use an index such as `[0]`; use `?? fallback` for indexes that may be out of range. |
| `FOX-T0085` | `missing_collection_value` | error | Missing value inside an array or object literal | Render-time guard: an element of a collection literal evaluated to missing. Static analysis reports `FOX-T0030` first. | Add `?? fallback` to that element. |
| `FOX-T0086` | `missing_argument` | error | Helper argument is missing | Render-time guard: a helper argument evaluated to missing. Static analysis reports `FOX-T0028` first. | Add `?? fallback` to the argument. |
| `FOX-T0087` | `helper_failure` | error | Helper failed | A registered helper returned an error. Its details are not exposed in the diagnostic. | Check the helper's inputs and its own logs or tests. |
| `FOX-T0088` | `helper_return_type_mismatch` | error | Helper returned the wrong type | A helper's result does not match its registered return type. | Fix the helper so it returns its declared type, or correct the declaration. |
| `FOX-T0089` | `non_scalar_interpolation` | error | Array or object interpolated | `$name` outputs strings, numbers, booleans and null only; arrays and maps must be iterated or formatted. | Use `<fox:each>` for arrays, or a helper that formats the collection as a string. |
| `FOX-T0090` | `invalid_dynamic_url` | error | Unsafe or invalid URL value | A value interpolated into a URL attribute (`href`, `src`, `action`…) at render time is not a valid URL, contains control characters, or uses a scheme other than http(s) (`href` also allows `mailto:` and `tel:`); some attributes also require a same-origin URL. | Use relative or http(s) URLs in data; validate user-supplied URLs before rendering. |
| `FOX-T0091` | `increased_render_limit` | error | Render limit above the engine limit | `RenderOptions::limits` can only lower the engine's limits for one render. | Use limits no greater than the engine's, or raise them on the `EngineBuilder`. |
| `FOX-T0092` | `cancelled` | error | Render or compile cancelled | The host cancelled the operation through `Cancellation`. | Nothing to fix in the template; retry if the cancellation was unintended. |
| `FOX-T0093` | `resource_limit.source_bytes` | error | Template source too large | The template or bundle source exceeds `Limits::source_bytes`. | Split the template into components, or raise `source_bytes` on the engine. |
| `FOX-T0094` | `resource_limit.input_bytes` | error | Data value too large | Data, bindings or a value built at render time exceed `Limits::input_bytes`. | Send less data, or raise `input_bytes` on the engine. |
| `FOX-T0095` | `resource_limit.output_bytes` | error | Rendered HTML too large | The output exceeds `Limits::output_bytes`. | Render less content (paginate), or raise `output_bytes`. |
| `FOX-T0096` | `resource_limit.work` | error | Work budget exhausted | Compiling or rendering used more than `Limits::work` units. | Reduce iteration or template size, or raise `work`. |
| `FOX-T0097` | `resource_limit.depth` | error | Nesting too deep | Expressions, data, types or components nest deeper than `Limits::depth`. | Flatten the structure, or raise `depth` (at most 128). |
| `FOX-T0098` | `resource_limit.modules` | error | Too many modules | A bundle has more than 128 modules. | Split the site into smaller bundles. |

### Configuration (`FOX-C`)

| Code | Maps from | Severity | Title | Explanation | Fix |
| --- | --- | --- | --- | --- | --- |
| `FOX-C0001` | `unclassified` | error | Unclassified configuration error | A configuration error has no code in this catalogue. This is a gap in Fox, not in your project. | Read the message and report it at https://github.com/lnavarrocarter/fox-framework/issues so it gets a code. |
| `FOX-C0002` | `max_body_bytes must be between 1 and isize::MAX` | error | Invalid `max_body_bytes` | `ServerConfig::max_body_bytes` is zero or larger than the platform can address. | Set `max_body_bytes` to a positive size, such as `1024 * 1024`. |
| `FOX-C0003` | `request, write and shutdown timeouts must be positive` | error | Zero server timeout | `request_timeout`, `write_timeout` and `shutdown_timeout` in `ServerConfig` must all be greater than zero. | Use positive durations, such as `Duration::from_secs(30)`. |
| `FOX-C0004` | `timeouts exceed the supported clock range` | error | Server timeout too large | A `ServerConfig` timeout cannot be added to the current time without overflowing the monotonic clock. | Use realistic timeouts (seconds or minutes), not `Duration::MAX`. |
| `FOX-C0005` | `max_connections is outside the supported range` | error | Invalid `max_connections` | `ServerConfig::max_connections` must be between 1 and Tokio's semaphore maximum. | Set `max_connections` to a positive number such as `1024`. |
| `FOX-C0006` | `health endpoint paths must be valid routes that do not conflict with existing routes` | error | Health endpoint path conflicts or is invalid | `HealthConfig::liveness_path` or `readiness_path` is not a valid route, or is already registered. | Use unused absolute paths such as `/health` and `/ready`. |
| `FOX-C0007` | `health endpoint paths must differ` | error | Liveness and readiness paths are equal | `HealthConfig` needs two different paths. | Give `liveness_path` and `readiness_path` different values. |
| `FOX-C0008` | `health cache_ttl must be at most 60 seconds` | error | Health `cache_ttl` too long | Readiness results may be cached for at most 60 seconds. | Set `cache_ttl` to 60 seconds or less. |
| `FOX-C0009` | `health total_timeout must be between 1 ns and 60 seconds` | error | Invalid health `total_timeout` | The total readiness deadline must be positive and at most 60 seconds. | Set `total_timeout` between 1 ns and 60 seconds, for example 5 seconds. |
| `FOX-C0010` | `health shutdown_grace must be at most 300 seconds` | error | Health `shutdown_grace` too long | The draining grace period is capped at 300 seconds. | Set `shutdown_grace` to 300 seconds or less. |
| `FOX-C0011` | `health check names must be 1-64 bytes of lowercase letters, digits, '-', '_' or '.'` | error | Invalid health check name | Health check names appear in readiness output and must be short lowercase identifiers. | Rename the check, for example `database` or `cache.redis`. |
| `FOX-C0012` | `health check timeouts must be positive` | error | Zero health check timeout | Each health check needs a positive timeout. | Return a positive `Duration` from the check's `timeout()`. |
| `FOX-C0013` | `at most 64 health checks may be registered` | error | Too many health checks | An app can register at most 64 health checks. | Combine related checks into one. |
| `FOX-C0014` | `health check names must be unique` | error | Health check registered twice | Two health checks share a name. | Give each check a unique name. |
| `FOX-C0015` | `health endpoints are already mounted` | error | Health endpoints mounted twice | `App::health_endpoints` can be called once per app. | Call `health_endpoints` once, with the final `HealthConfig`. |
| `FOX-C0016` | `observation event capacity must not exceed 4096` | error | Observation capacity too large | `Observability::new` keeps at most 4096 recent events. | Use a capacity from 0 to 4096. |
| `FOX-C0017` | `render concurrency is outside the supported range` | error | Invalid render concurrency | `HttpRenderer::new` needs a concurrency between 1 and Tokio's semaphore maximum. | Use a positive concurrency such as the number of CPU cores. |
| `FOX-C0018` | `invalid finite stream limits` | error | Invalid stream limits | `StreamLimits` must be finite and consistent: queue 1–256, item 1 byte–1 MiB, total at least one item, positive counts and lifetime. | Start from `StreamLimits::default()` and change one field at a time. |
| `FOX-C0019` | `invalid WebSocket origin` | error | WebSocket origin is not a URL | An entry in `WebSocketOrigins::new` cannot be parsed as a URL. | Write origins as `https://example.com`. |
| `FOX-C0020` | `invalid or duplicate WebSocket origin` | error | WebSocket origin not canonical or repeated | Origins must be canonical http(s) origins with no path or trailing slash, unique, at most 64 and 2048 bytes each. | Use the exact origin form, such as `https://example.com`, once. |
| `FOX-C0021` | `invalid finite room limits` | error | Invalid room limits | `RoomsConfig` counts, queue capacity and message size must be within their documented bounds. | Start from `RoomsConfig::default()` and keep every limit positive and within bounds. |
| `FOX-C0022` | `CORS origins and methods must not be empty` | error | Empty CORS allowlist | `CorsConfig` needs at least one origin and one method. | List the exact origins and methods the browser client uses. |
| `FOX-C0023` | `CORS requires canonical HTTP(S) origins` | error | CORS origin not canonical | CORS origins must be exact http(s) origins: no wildcard, path, credentials or trailing slash. | Use origins such as `https://app.example.com`. |
| `FOX-C0024` | `invalid CORS origin header` | error | CORS origin is not a valid header value | A canonical origin could not be encoded as a header value. This is a defensive check. | Use an ASCII origin. |
| `FOX-C0025` | `CORS wildcard methods are not supported` | error | CORS wildcard method | Fox requires explicit CORS methods; `*` is rejected. | List the methods, such as `GET` and `POST`. |
| `FOX-C0026` | `invalid CORS method list` | error | CORS methods cannot be encoded | The method list could not be encoded as a header value. This is a defensive check. | Use standard method names. |
| `FOX-C0027` | `invalid CORS header name` | error | Invalid CORS header name | An allowed header is not a valid HTTP header name. | Use header names such as `content-type`. |
| `FOX-C0028` | `CORS wildcard headers are not supported` | error | CORS wildcard header | Fox requires explicit CORS headers; `*` is rejected. | List the request headers the client sends. |
| `FOX-C0029` | `invalid CORS header list` | error | CORS headers cannot be encoded | The header list could not be encoded as a header value. This is a defensive check. | Use standard header names. |
| `FOX-C0030` | `rate limits must be finite and positive` | error | Invalid rate limit | `RateLimitConfig` capacity, `max_keys` and `refill_per_second` must be positive and finite. | Use positive values, such as capacity 60 and refill 1.0 per second. |
| `FOX-C0031` | `rate limit duration is out of range` | error | Rate limit refill too slow | The time to refill one token, or the whole bucket, does not fit a `Duration`. | Raise `refill_per_second` or lower `capacity`. |
| `FOX-C0032` | `rate limit duration is out of clock range` | error | Rate limit refill time out of range | The refill time is zero or too large for the monotonic clock. | Choose a `refill_per_second` that gives refill times between a nanosecond and years. |
| `FOX-C0033` | `invalid or forbidden static publication path` | error | Invalid static asset path | Static paths use ASCII letters, digits, `-`, `_`, `.`, `~` and `/`, and must not expose hidden, source, configuration or credential files. | Publish only public files, at paths such as `/site.css`. |
| `FOX-C0034` | `static publication paths collide` | error | Static asset paths collide | Two static assets have the same path, ignoring ASCII case. | Give each asset a distinct path. |
| `FOX-C0035` | `invalid static MIME type` | error | Invalid static MIME type | A static asset's content type is not a valid MIME type. | Use a type such as `text/css; charset=utf-8`. |
| `FOX-C0036` | `invalid static MIME header` | error | Static MIME type cannot be encoded | A validated content type could not be encoded as a header value. This is a defensive check. | Use an ASCII MIME type. |
| `FOX-C0037` | `invalid static publication path` | error | Published asset path is not absolute | A path from a site publication does not start with `/`. This is a defensive check. | Publish routes that start with `/`. |

### Contract files (`FOX-K`)

| Code | Maps from | Severity | Title | Explanation | Fix |
| --- | --- | --- | --- | --- | --- |
| `FOX-K0001` | `unclassified` | error | Site rejected | `fox.site.json` or a file it names was rejected for a reason without a more specific code, such as an I/O error. | Read the message; it names the problem. Report missing codes at https://github.com/lnavarrocarter/fox-framework/issues. |
| `FOX-K0002` | `json_syntax` | error | File is not valid JSON | A JSON file (the site manifest, page data or bindings) could not be parsed. | Fix the JSON at the reported position: check commas, quotes and brackets. Comments are not allowed. |
| `FOX-K0003` | `manifest_schema` | error | Manifest does not match the `fox.site.json` schema | The manifest has an unknown field, a missing required field or a value of the wrong type. Unknown fields are rejected so that typos are not ignored. | Compare with the manifest that `fox site new` creates: `format_version`, `data_type`, `records`, `templates`, `pages`, `assets` and `output`. |
| `FOX-K0004` | `invalid site version or resource limits` | error | Unsupported manifest version or limits | `format_version` must be 1, and `limits` must be positive and no larger than Fox's ceilings. | Set `"format_version": 1` and remove `limits` to use the defaults. |
| `FOX-K0005` | `output must be one non-hidden project directory` | error | Invalid output directory | `output` must be one directory name inside the project, not hidden and not nested. | Use a name such as `"output": "dist"`. |
| `FOX-K0006` | `invalid project-relative path` | error | Invalid project path | Paths in the manifest are relative ASCII paths inside the project, with `/` separators and no `..`, `.`, `\`, `:` or empty segments. | Write paths such as `templates/page.fox`. |
| `FOX-K0007` | `invalid publication route` | error | Invalid publication route | Routes start with `/` and use ASCII without `%`, `?`, `#`, `\`, `:` or `*`. | Use routes such as `/` or `/about/`. |
| `FOX-K0008` | `publication route/output collision` | error | Two routes write the same output | Two pages or assets map to the same output file, ignoring case, or one is inside the other's path. | Give each page and asset a distinct route. |
| `FOX-K0009` | `source, configuration or secret is not a public asset` | error | Private file published as an asset | Assets cannot be hidden files, `.fox`/`.rs`/`.toml`/`.lock`/key files, the manifest, or names containing `secret` or `credential`. | Publish only public files such as CSS, images and fonts. |
| `FOX-K0010` | `invalid publication file count` | error | No pages or too many files | A site publishes at least one page or asset and at most `limits.files`. | Add a page, or raise `limits.files`. |
| `FOX-K0011` | `unreadable_file` | error | Referenced file cannot be read | The manifest names a file that does not exist or cannot be read. | Create the file, or fix the path relative to the directory of `fox.site.json`. |
| `FOX-K0012` | `input is not a regular file` | error | Referenced path is not a regular file | Manifest paths must name regular files; directories, devices and symlinks are rejected. | Point the path at a regular file. |
| `FOX-K0013` | `source must be UTF-8` | error | Template is not UTF-8 | Templates and Markdown sources must be valid UTF-8. | Save the file as UTF-8. |
| `FOX-K0014` | `site input byte limit exceeded` | error | Site inputs too large | All files the manifest reads together exceed `limits.input_bytes`. | Reduce the inputs, or raise `limits.input_bytes`. |
| `FOX-K0015` | `site input file limit exceeded` | error | Too many input files | The manifest reads more than `limits.files` files. | Reduce the number of files, or raise `limits.files`. |
| `FOX-K0016` | `site output byte limit exceeded` | error | Site output too large | Generated pages and assets together exceed `limits.output_bytes`. | Publish less, or raise `limits.output_bytes`. |
| `FOX-K0017` | `page module shadows a common module` | error | Page module reuses a shared module ID | A page's `modules` entry has the same ID as an entry in `templates`. | Rename the page module ID. |
| `FOX-K0018` | `Markdown source byte limit exceeded` | error | Markdown file too large | A Markdown module is larger than Fox converts. | Split the Markdown into several modules. |
| `FOX-K0019` | `generated Markdown source byte limit exceeded` | error | Converted Markdown too large | The template generated from a Markdown module is too large. | Split the Markdown into several modules. |
| `FOX-K0020` | `duplicate explicit Markdown heading ID` | error | Markdown heading ID repeated | Two headings in one Markdown module use the same explicit `{#id}`. | Give each heading a unique ID. |
| `FOX-K0021` | `Markdown output must be UTF-8` | error | Converted Markdown is not UTF-8 | The HTML generated from Markdown was not UTF-8. This is a defensive check. | Save the Markdown as UTF-8. |
| `FOX-K0022` | `invalid manifest path` | error | Invalid manifest path | The manifest path has no UTF-8 file name. | Pass the path of a `fox.site.json` file. |
| `FOX-K0023` | `rules_not_checked` | info | Publication totals not checked | The total input bytes and total output bytes limits need every file read and every page rendered, so `fox check` checks them only once the manifest has no other errors. | Fix the errors above and run `fox check` again. |

### Project checker (`FOX-P`)

| Code | Maps from | Severity | Title | Explanation | Fix |
| --- | --- | --- | --- | --- | --- |
| `FOX-P0001` | `template_not_checked` | info | Template not checked | This `.fox` file is not referenced by any `fox.site.json`. Its data type and helpers are registered in Rust, which `fox check` cannot see yet, so it was not compiled. | Compile it in a Rust test with the same `EngineBuilder` your app uses, or list it in a `fox.site.json`. |
| `FOX-P0002` | `site_feature_missing` | error | Site manifest not checked | This `fox` (or library) build has no `site` feature, so `fox.site.json` and its templates were not checked. An unchecked manifest is an error, never a pass. | Install the CLI with the `site` feature, `cargo install --path . --locked --features site` from a Fox checkout, then run `fox check` again. |
| `FOX-P0003` | `unreadable_path` | error | Project path cannot be read | `fox check` could not read a directory, or an entry whose kind it could not tell, anywhere in the project. Nothing under it was checked, so the run is an error, never a pass, even outside every site found. | Check the path's permissions, or remove the broken entry. |
| `FOX-P0004` | `walk_limit` | error | Project too large to check completely | `fox check` stops after 10,000 entries or 32 directory levels; files beyond that were not checked, so the run is an error, never a pass. | Run `fox check` on a subdirectory. |
| `FOX-P0005` | `manifest_link_not_followed` | error | Linked site manifest not checked | A `fox.site.json` in the project is a symbolic link. `fox site build` opens manifests without following links and refuses it, so `fox check` does not check it through the link either. | Replace the link with the manifest file, or run `fox check` on the directory that holds the real manifest. |
| `FOX-P0006` | `link_not_followed` | warning | Linked file not followed | A symbolic link to a file in the project is broken, points outside the project directory, or points into a directory `fox check` skips (hidden, `target`, `node_modules`), so `fox check` did not follow it. | Point the link inside the project, remove it, or run `fox check` on its target. |
| `FOX-P0007` | `directory_link_not_followed` | error | Linked directory not checked | A symbolic link to a directory points outside the project directory, or into a directory `fox check` skips (hidden, `target`, `node_modules`) and straight at a directory holding a `fox.site.json`, so nothing behind it was checked; an unchecked directory is an error, never a pass. Any other link into a skipped directory is skipped silently, like the directory itself. | Run `fox check` on the link's target, or replace the link with the directory. |
| `FOX-P0008` | `non_utf8_name` | error | Path name is not UTF-8 | A directory name anywhere in the project, or a file name inside a site or named like a `.fox` file or `fox.site.json`, is not valid UTF-8. Manifests name files in UTF-8, so nothing under that name can be checked or built. | Rename the file or directory with a UTF-8 name. |
| `FOX-P0009` | `template_not_compiled` | error | Template not compiled | The `.fox` file passed to `fox check` is referenced by its `fox.site.json`, but other errors reported with it (in the manifest's schema, records or data) stopped the check before the template was compiled. | Fix the errors reported with it, then run `fox check` on the template again. |
| `FOX-P0010` | `unreadable_path_outside_sites` | warning | (reserved) Path outside every site cannot be read | No longer emitted. It was a warning for an unreadable path outside every site found; such a path is a directory (or of unknown kind) that may hold a site, so it is now `FOX-P0003`, an error. | Check the path's permissions if it holds a site, or run `fox check` on the site's directory. |
| `FOX-P0011` | `non_utf8_name_outside_sites` | warning | Name outside every site is not UTF-8 | A file name outside every site `fox check` found is not valid UTF-8. It is not named like a `.fox` file or a `fox.site.json`, so no site uses it. A directory with such a name is `FOX-P0008`, an error, because nothing under it was checked. | Rename it with a UTF-8 name if a site should use it. |

### Generators (`FOX-G`)

| Code | Maps from | Severity | Title | Explanation | Fix |
| --- | --- | --- | --- | --- | --- |
| `FOX-G0001` | `invalid_name` | error | Name is not a snake_case identifier | `fox gen` names a module, its functions and (for plugins) the plugin after `<name>`, so it must be a lowercase ASCII letter followed by lowercase letters, digits and single `_`, at most 48 bytes, without a trailing `_`. | Use a snake_case name such as `users` or `audit_log`; the message suggests one when it can. |
| `FOX-G0002` | `reserved_name` | error | Name is a Rust keyword or a used crate | A module named like a keyword (`fn`, `gen`, `self`...) does not compile, one named like a crate the generated code uses (`std`, `http`, `serde_json`...) would shadow it, and one named like a module list of fox gen (`routes`, `plugins`, `adapters`) fails clippy's module_inception or reads as the wrong kind. | Choose another name, for example with a suffix: `type_api` instead of `type`. |
| `FOX-G0003` | `file_exists` | error | Generated module already exists | The file `fox gen` would create, `src/<routes\|plugins\|adapters>/<name>.rs`, is already there. `fox gen` never overwrites a file unless asked. | Choose another name, or pass `--force` to regenerate the module (its registration lines are not duplicated). |
| `FOX-G0004` | `invalid_method` | error | Method is not supported by fox gen route | `fox gen route --method` takes GET, POST, PUT, PATCH or DELETE, in capitals. Fox answers `HEAD` like `GET`. | Pass one of GET, POST, PUT, PATCH or DELETE, such as `--method POST`. |
| `FOX-G0005` | `invalid_path` | error | Route path is not accepted | A generated route path starts with `/`, has no empty segment or trailing `/`, is at most 200 bytes, and has segments of `A-Z a-z 0-9 . _ ~ -` or `:param` with a snake_case parameter name used once. A plugin's generated route takes no parameters. | Write the path like `/users/:id` or `/v1/orders`. |
| `FOX-G0006` | `route_taken` | error | Route is already registered | The same method and path shape (literal segments equal, `:param` segments in the same places) is already registered in `src/` with a literal `Method::X, "/path"` or a generated module's `METHOD` and `PATH`. Fox's router would refuse the second one. | Choose another path or method, or change the existing route first; `fox inspect` lists every route. |
| `FOX-G0007` | `unknown_dependency` | error | Plugin dependency is not a generated plugin | `fox gen plugin --depends-on <name>` must name a plugin made by `fox gen plugin` and already registered in `src/lib.rs`: Fox needs a plugin's dependencies registered, and starts them, before it. A plugin cannot depend on itself. | Generate the dependency first (`fox gen plugin <name> --write`), then the plugin that depends on it. |
| `FOX-G0008` | `not_a_fox_project` | error | Not a project made by fox new | `fox gen` works on the layout `fox new` creates: `Cargo.toml`, and `src/lib.rs` with `pub fn app(config: ServerConfig)`. | Run `fox gen` in the project directory or pass `--project <dir>`; create a project with `fox new <dir>`. |
| `FOX-G0009` | `insertion_point_missing` | error | Insertion marker missing or repeated | `fox gen` changes existing files only at marker lines: `// fox:gen:modules` where `pub mod` lines go and `// fox:gen:register` inside `pub fn app` before `Ok(app)`, each exactly once. Projects made before the markers existed, or edited, lack them. | Add the marker line the message names, exactly once, at the place it describes, then run `fox gen` again. |
| `FOX-G0010` | `unsupported_manifest` | error | Cargo.toml dependency cannot be edited | `fox gen` enables `fox-framework` features only on a one-line `fox-framework = "<version>"` or `fox-framework = { ... }` entry in `[dependencies]`; a `[dependencies.fox-framework]` table, a multi-line entry, a comment or `workspace = true` is left alone. | Add the features the message names to the fox-framework dependency yourself, then run `fox gen` again. |
| `FOX-G0011` | `path_outside_project` | error | Path leaves the project | Every file `fox gen` reads or writes is a plain path inside the project root, reached without symbolic links, so a link cannot redirect a write outside the project. | Replace the symbolic link with a real directory or file, or run `fox gen` where the files really are. |
| `FOX-G0012` | `invalid_option` | error | Option value is out of range | An option value is outside its documented range or repeated: `--timeout-ms` is 1 to 60000, and each `--depends-on` is given once, at most 16 times. | Pass a value within the range `fox gen <generator> --help` shows. |
| `FOX-G0013` | `project_changed` | error | Project changed after planning | A file `fox gen --write` planned to create or change was created or modified before it was written, so the plan no longer applies. Nothing was written. | Run `fox gen` again to plan against the current files. |
| `FOX-G0014` | `write_failed` | error | Writing the plan failed | Creating a directory, staging a file or renaming it into place failed. `fox gen` stages every file first and restores the files it already replaced, so the project is left as it was unless the message says restoring failed too. | Fix the cause in the message (permissions, disk space), then run `fox gen --write` again. |
<!-- fox:diagnostic-catalogue:end -->
