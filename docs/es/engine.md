# Motor Fox experimental y creación con IA

[Guía](index.md) | [English](../en/engine.md)

La rama de implementación H2 añade `fox_framework::template`: compilador tipado
y renderer HTML acotado. Esta guía describe el core de fuente individual,
no un release ni conformidad completa de H2. Ver por separado los adaptadores
implementados de [composición](composition.md), [sitios](sites.md) y
[HTTP](http-adapters.md). No confundir la alpha inicial
solo HTTP ni los contratos históricos H1 con esta implementación.

## Ejecutar la entrega vertical

En la rama de implementación del motor:

```sh
cargo run --locked --example marketing
cargo test --locked --test template
```

El [ejemplo marketing](../../examples/marketing.rs) registra un esquema cerrado
`Page` y un helper Rust versionado, compila un documento y renderiza contenido
humano y JSON generado simulado. También imprime el contrato para generación.
No llama a modelos/red ni publica archivos.

## Contratos compartidos ejecutables

```sh
cargo test --locked --lib template::conformance -- --nocapture
cargo test --locked --doc
```

El [harness](../../src/template/conformance.rs) lee directamente los cinco JSON
compartidos. De sus 109 casos, **104 ejercitan el motor real**:
22 Input, 25 tipos, 19 helpers, 25 expresiones y 13 escenarios de recursos.
Otro caso comprueba la asociatividad en el AST del parser real.
La inmutabilidad del registro tiene un doctest compile-fail separado en `Engine`.
Tres casos etiquetados NaN/infinito **no son ejecuciones del motor**:
`serde_json::Value` no puede representarlos. Las etiquetas son metadatos de
fixtures, no formatos admitidos de plantillas/valores externos. Los seis tests
Rust del harness son runners/regresiones, no seis vectores individuales.

Compilación, valores resueltos/Missing y HTML normalizado usan el mismo pipeline
de producción. Se comprueban trazas de helpers, orden de cálculos, errores
tipados, recursos y las aserciones solicitadas de ubicación/redacción.
Las etiquetas estático/dinámico designan esa primitiva compartida; estos tests
no implementan ni certifican adaptadores de sitios/HTTP.

Los vectores de recursos tienen fuente real, límites numéricos y mocks
cooperativos: trabajo compartido entre helpers, comprobaciones antes de asignar,
cancelación, error sin salida truncada y reutilización del plan tras agotamiento.
Los mocks son closures Rust de test, no helpers incorporados. Campos o
comportamientos desconocidos fallan. Los fixtures se incluyen en el crate y CI
también ejecuta el harness empaquetado.

Las categorías históricas se mapean explícitamente a códigos concretos:
`type_mismatch` incluye errores de argumentos/resultados/suma según la fase;
`incompatible_result_type` corresponde a `result_type_mismatch`;
`return_type_mismatch` a `helper_return_type_mismatch`;
`missing_argument_value` a `argument_type_mismatch` estático;
`duplicate_helper` a `invalid_helper_registration`;
`non_finite_result` a `non_finite_number`;
`invalid_syntax` a `syntax_error`/`invalid_number`;
`budget_exhausted` a `resource_limit` exclusivamente de `work`;
`resource_limit_exceeded` a `resource_limit`;
`invalid_resource_configuration` a `increased_render_limit`;
`render_cancelled` a `cancelled`; y
`collection_requires_transform` a `non_scalar_interpolation`.
Los recursos `source`/`output` corresponden a `source_bytes`/`output_bytes`.
Las demás categorías coinciden exactamente; no basta con cualquier error.

El harness detectó una divergencia de diagnóstico: la sintaxis JSON numérica
válida `1e400` ahora devuelve `non_finite_number`, no `invalid_number`.
Las regresiones conservan gramática JSON estricta y cubren overflow con signo,
underflow finito, cero negativo y extremos binary64.

## Fronteras y coherencia del esquema

La [tarea #62](https://github.com/lnavarrocarter/fox-framework/issues/62) añade
casos dirigidos en [las pruebas de integración](../../tests/template.rs), sin
modificar los 109 vectores históricos ni ampliar el lenguaje. Cinco tests
adicionales ejercitan el compilador/render reales con tablas de casos.

Se valida `contentSchema` contra su metaesquema draft 2020-12 y después se
compila con el validador independiente `jsonschema`. Los mismos objetos
completos `data`/`bindings` se validan independientemente y se renderizan con
Fox. El validador es solo dependencia de desarrollo, sin features de resolución
HTTP/archivos; no forma parte del renderer de producción ni del adaptador WASM.

| Frontera | Esquema exportado | Render real |
| --- | --- | --- |
| Registros anidados, miembros de arrays/mapas, campos opcionales y nullable | Exige estructura declarada | Misma aceptación/rechazo en los casos dirigidos |
| Campos requeridos ausentes, claves desconocidas, tipos inválidos y overrides de calculados | Rechaza | Se comprueba diagnóstico tipado |
| Input con default omitido / override explícito válido | Acepta | Aplica default / override |
| Índice de array negativo o fraccionario | Acepta el tipo number | `invalid_index` |
| URL dinámica ensamblada no permitida | Acepta el tipo string | `invalid_dynamic_url` |
| Operandos finitos cuya suma desborda | Acepta tipos de operandos | `non_finite_number` |
| Techos por render de fuente/entrada/salida reducidos | No codifica presupuestos de ejecución | `resource_limit` |

La coherencia es estructural, no una promesa de render exitoso para todo
objeto válido según el esquema. Las reglas de expresiones, política de URLs,
resultados calculados y presupuestos no se codifican en este esquema; el motor
los comprueba igualmente. Resolver Missing/null de colecciones antes de
acceder a miembros; el compilador rechaza acceso inválido incluso con fallback
externo.

Los casos también comprueban claves vacías/ausentes/null de mapas, índices
fuera de rango frente a inválidos, escape de texto/atributos sin interpolación
recursiva, spans de URLs por contexto y recuperación sobre el mismo plan.
Se prueban límites exactos de entrada lógica UTF-8, salida HTML escapada y
bytes de fuente, además de un byte por debajo. CI ejecuta estas pruebas también
desde el crate empaquetado. Es cobertura dirigida, no fuzzing, conformidad H2
completa, sanitización HTML ni certificación de producción/móvil.
El [smoke de fuzzing acotado](fuzzing.md) separado añade mutaciones guiadas por
cobertura y corpus reproducible, no convierte estas pruebas en demostración exhaustiva.

## Pipeline y API pública

`EngineBuilder` registra esquemas `Record` con nombre, la raíz `data`, helpers
y límites. `build` valida y congela el registro. Envolver el motor en `Arc`
y llamar `compile` para obtener un `CompiledTemplate` reutilizable.

El parser de declaraciones genera un AST de expresiones con ubicaciones,
valida tipos/dependencias y ordena cálculos de forma determinista. HTML usa un
parser HTML5 especializado y se compila a un plan propio. Builds estáticos y
aplicaciones dinámicas llaman `render(data, bindings)` para obtener HTML
completo. No hay dos implementaciones distintas del lenguaje.

`contract()` exporta JSON Schema draft 2020-12 en `contentSchema`, más nombres,
versiones y firmas de helpers. Validar el objeto completo generado con `data`
y `bindings`; `render` vuelve a exigir los tipos del motor. Las referencias de
tipos de helpers usan las definiciones del esquema de contenido.
El contrato también informa techos y el modelo binary64/mapa sin orden.
El esquema no demuestra veracidad, calidad del diseño ni permiso de publicación.

## Valores, registros y expresiones

Se admiten strings, booleans, números binary64 finitos, nullable, arrays, mapas
y registros con nombre. Los campos son requeridos por defecto u opcionales
explícitos, sin defaults/cálculos dentro de esquemas. Campos/bindings desconocidos,
registros recursivos y sobrescrituras de calculados producen error.

Expresiones con `+`, `??`, paréntesis, helpers tipados, literales de colección y
acceso. `+` tiene mayor precedencia que `??`; ambos asocian a la izquierda.
Los accesos tienen mayor precedencia. Campos de registro con punto; arrays
con índices numéricos y mapas con claves string. Claves ausentes, campos
opcionales omitidos e índices válidos fuera de rango producen Missing.
Índices inválidos, campos no declarados y acceso sobre null/Missing fallan.
Resolver Missing antes de pasarlo a helpers o devolver un calculado.

Arrays conservan orden. Mapas no prometen orden de recorrido; los helpers
deben definirlo antes de enumerar de forma observable. Valores de literales
se evalúan en orden de fuente; claves repetidas y comas finales se rechazan.
El JSON externo llega como `serde_json::Value`; rechazar claves duplicadas de
su texto original corresponde al decodificador de aplicación cuando se exija.

Declaraciones antes del HTML. Identificadores ASCII sensibles a mayúsculas,
con nombres de lenguaje/tipos reservados. Strings/números con sintaxis JSON,
sin comentarios, strings entre comillas simples, backticks ni surrogates Unicode
aislados. Los números usan conversión binary64 de serde_json, normalizando cero
negativo y quitando `.0` innecesario, también antes de un exponente.

## HTML y diagnósticos

Interpolar inputs declarados con `$name`; `$$` representa un dólar.
No se admiten `{{...}}` ni directivas ejecutables históricas. Sin bypass de
HTML crudo. Las colecciones requieren transformación explícita a escalares.
El renderer normaliza HTML, no conserva el formato original.

Interpolación solo en contextos de texto/atributos revisados; los demás fallan,
no reciben escape genérico. Se rechazan elementos script/style y SVG/MathML
completos en esta entrega. Usar enlaces a CSS externo.
href/src dinámicos validan el valor completo: relativo/fragmento/http/https,
más mailto/tel solo en href; rechazar controles y otros esquemas.
href dinámico solo en `a`/`area`, y en `link` solo con `rel` estático revisado;
src dinámico solo en `img`/`source`/`audio`/`video`/`track`. Los links de
stylesheet/icon/preload/manifest deben resolver al mismo origen (relativos).
`base`, `embed`, `object` y otros elementos rechazan URLs dinámicas.
Atributos dinámicos limitados a id/class/title/alt/role/placeholder/value,
aria-label/aria-description y href/src. También se rechazan elementos template,
noscript, iframe, xmp, noembed, noframes y plaintext por sus contextos especiales
no soportados. Atributos estáticos de eventos/style y URLs estáticas siguen
siendo contenido de autor confiable, sin sanitización ni filtro URL.

`Diagnostic` expone código, rango opcional de bytes de la fuente y recurso,
no valores de argumentos ni texto privado de fallos nativos. Mapeo HTTP,
aislamiento del preview y publicación corresponden a la aplicación.
Panics/efectos externos de helpers confiables no quedan aislados.

## Contabilidad de recursos

Defaults por operación: fuente 256 KiB, entrada/valor lógico 1 MiB, HTML 2 MiB,
profundidad 64 y 1.000.000 unidades de trabajo. Profundidad configurable con
techo de implementación 128. El render solo puede reducir límites del motor.

El trabajo descuenta nodos de sintaxis/valores y bytes recorridos/copiados, no
tiempo CPU. El tamaño lógico cuenta bytes UTF-8 de strings/claves, entradas de
colecciones y ocho bytes por escalar. Datos/bindings comparten presupuesto de
entrada; también se comprueban valores materializados y argumentos/resultados
de helpers. Es contabilidad lógica conservadora, no medición del heap/allocator.
La memoria del compilador (fuente expandida, arena DOM, atributos) se acota con
un techo derivado de `source_bytes` (256 bytes por byte de fuente más 64 KiB) y
se informa como `source_bytes`; nunca consume `input_bytes`, que solo acota
datos, bindings y valores de helpers. El markup denso cuesta unas 5-6 unidades
de trabajo por byte de fuente, así que `work` sigue siendo el límite práctico.
Las cadenas `data.a.b[0]` se resuelven por referencia: solo se copia y cobra el
valor seleccionado, no toda la raíz de datos. La profundidad de un valor se mide
desde su propia raíz, sin sumar la expresión o el markup que lo alcanza.
Fuente/profundidad compiladas se contrastan también con los límites por render.
Cancelación cooperativa. Los helpers descuentan trabajo antes de procesar o
asignar; validar resultados no revierte una asignación nativa excesiva.

## Frontera IA y pendientes

Un agente externo lee esquemas, genera datos o propone `.fox`, recibe
diagnósticos y reintenta con límites propios. No registra helpers nativos ni
obtiene capacidades del host desde la plantilla. Priorizar plantillas revisadas
con datos generados antes de permitir diseños generados.

Las plantillas generadas requieren revisión y preview aislado antes de promoción:
**compilar no sanitiza** el HTML estático de un autor confiable.
No se implementan proveedores, reparación autónoma ni publicación.
El [MVP WASM](wasm.md) tiene preview sandbox con esquema fijo, no un servicio
general de preview para autores ni app móvil nativa.
[Composición](composition.md), [comandos de sitios](sites.md) y
[adaptadores HTTP](http-adapters.md) están implementados en la rama H3/H4 sin fusionar.
Siguen pendientes campañas largas, revisión independiente, aceptación móvil real y conformidad más amplia
del lenguaje/HTML. Ejecutar estos vectores históricos no demuestra H2 completo
ni preparación para producción.
