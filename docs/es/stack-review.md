# Revisión de consolidación de la pila H1/H2

[Guía](index.md) | [English](../en/stack-review.md)

## Alcance y decisión

Revisión funcional y de contratos para
[#70](https://github.com/lnavarrocarter/fox-framework/issues/70), antes de
composición H3. La implementación revisada es el árbol acumulado en
`210b82e84e26dac71c25aaa5d00e4cb430b5e5be`, no la rama histórica por defecto.
La consolidación cambia documentación, cobertura de ramas CI y resolución del test
CLI offline, no capacidades del motor ni comportamiento de las apps generadas.

El propietario aprobó composición en el motor compartido para adaptadores
estáticos/HTTP/WASM y **preparar y revisar PR sin fusionar**. Esto no aprueba una
gramática, publicación, release, paridad heredada ni compatibilidad en dispositivos
reales. Los contratos detallados H3/H4 requieren revisión propia; #70 no los implementa.

Se confirmó y corrigió un defecto de reproducibilidad del test offline descrito
abajo; no una regresión nueva de código productivo en los caminos examinados.
No es prueba exhaustiva, auditoría
de seguridad independiente, aceptación móvil ni aprobación de H2 completo.

## Pila fijada

| PR | Head revisado | Base |
| --- | --- | --- |
| #44 | `252597cff73fb64c9eb799a0f9c1f8c98f8dfc46` | `main` |
| #57 | `51b738351f8459a8e3dde0b668f2757301762c74` | #44 |
| #59 | `ed03be1c07b5133febadb970df9bcbfbfec292ab` | #57 |
| #61 | `fe9a7eaf1f8b830077a3e215d700c3ccc2da76da` | #59 |
| #64 | `7b83dc913ecf69df68c0e76ff0ae20e5355cea5e` | #61 |
| #66 | `1ef736afb9e6480ce431863d3eac2718a79b2f8a` | #64 |
| #67 | `3f7c24f4343c7d8fa072b87e179f28d84b0ac3c9` | #66 |
| #69 | `210b82e84e26dac71c25aaa5d00e4cb430b5e5be` | #67 |

Se inspeccionó `main` en `fd888a62bd762a986094cfb9b9ca9a216034a3c0`.
Su árbol TypeScript, incluidos `package.json`, `packages`, `tsfox` y `website`,
sigue en el historial Git. La sustitución de #44 es deliberada, no compatibilidad
de fuentes/API. Conservar historia no equivale a mantener una distribución TypeScript.

## Trazabilidad de contratos e implementación

| Área | Evidencia y conclusión |
| --- | --- |
| HTTP/CLI por defecto | `src/app.rs:41`, `:85`, `:114`; `src/router.rs:123`; `src/bin/fox.rs:27`. Se mantienen apps independientes, rutas exactas, métodos, precedencia literal y ausencia de prefijo `/api` automático. `fox new` crea una app HTTP Rust sin sobrescribir un directorio existente. |
| Ciclo de vida y fronteras | `src/server.rs:36`, `src/request.rs:39`, `:44`, `tests/http.rs`. Los plazos de headers y cuerpo/handler son separados; cuerpo, conexiones y drenaje están acotados. La identidad es el peer TCP, no headers de proxies. Decodificar JSON exige su media type; no es validación de aplicación. |
| Tipos e inputs | `src/template/schema.rs:81`, `:110`, `src/template/mod.rs:158`, `:281`. Records cerrados no recursivos, opcional distinto de nullable, binary64 finito y presupuestos independientes coinciden con el contrato implementado. Bindings/defaults se validan antes de llamar helpers nativos. |
| Expresiones y helpers | `src/template/analyze.rs`, `src/template/eval.rs`. Las comprobaciones estáticas incluyen ramas omitidas, ciclos y firmas. El coalescing hace cortocircuito en ejecución; los fallos de helpers se sanitizan. Los helpers confiables siguen siendo responsables de pureza/cooperación; no hay aislamiento de panics ni efectos nativos. |
| HTML | `src/template/html.rs`. Se comparten planificación HTML5, codificación contextual y validación de URLs dinámicas ensambladas. Los contextos no admitidos fallan, sin interpolación de HTML crudo. El HTML del autor es confiable, no sanitizado. |
| Exportación y fixtures | `src/template/mod.rs:377`, `src/template/conformance.rs`, `tests/template.rs:569`. La estructura draft-2020-12 exportada se comprueba independientemente. URLs, índices, aritmética, Missing y presupuestos son semántica del motor, no promesas del JSON Schema. |
| Portabilidad y paquete | `Cargo.toml`, `src/lib.rs`, `Dockerfile`, CI. HTTP/CLI conservan `server` por defecto; el núcleo no adquiere acceso a archivos/red/modelos. El crate incluye sus fixtures. Docker copia crates del workspace y targets de tests declarados antes de compilar. |
| Adaptador navegador | `crates/fox-wasm-demo`, `examples/wasm`, `scripts/test_wasm.mjs`. Se ejercitan render real `.fox`/WASM, igualdad nativa, preview aislado, rechazo de respuestas obsoletas, terminación/recreación del Worker y limpieza acotada del perfil. Es un esquema fijo no publicado, no un runtime genérico de sitios. |

Los 109 vectores históricos conservan su clasificación: **104 ejecuciones del
motor, una comprobación AST, una prueba compile-fail del registro y tres valores
no representables en JSON**. Reejecutar con otras features o desde el paquete no
añade cobertura única. Las [pruebas de frontera](engine.md) ejercitan coherencia
schema/runtime y recuperación tras errores sin debilitar los vectores originales.

## Carencias esperadas, no funciones completadas

El [borrador del lenguaje](fox-language.md) es histórico. La
[guía del motor](engine.md) identifica lo disponible; composición, slots,
iteración y builder real de sitios no existen en el head revisado. Necesitan
un contrato compartido revisado por separado, no concatenación de HTML sin validar
en un adaptador.

La website Python/rustdoc es un prototipo de contenido/diseño, no aprobado para
publicación ni renderizado por Fox. Un viewport Chromium de 390px no constituye
aceptación Android/iOS/Safari/WebView/apps nativas. El
[smoke fuzz acotado](fuzzing.md) no es cobertura exhaustiva ni certificación.
Los presupuestos lógicos JSON/salida no limitan heap ni memoria lineal WASM.
La cancelación cooperativa no interrumpe forzosamente código nativo arbitrario.

H4 todavía necesita integración del renderer, validación tipada, archivos estáticos
confinados, CORS, rate limiting acotado, OpenAPI y observabilidad. El middleware
actual no los proporciona automáticamente. Errores de transporte/parser/cuerpo/plazo
pueden ocurrir fuera de la cadena de middleware de aplicación.

## Gate de verificación

La primera ejecución CI de consolidación,
[#46933766933](https://github.com/lnavarrocarter/fox-framework/actions/runs/46933766933),
falló en `tests/cli.rs:64` sobre el head
`2299c01364c094b0ca8df93da73238e51409a628`. El scaffold nuevo no tenía lockfile;
`cargo check --offline` intentó resolver dependencias desde cero, pero la versión
cacheada `pin-project-lite 0.2.18` había sido retirada del índice. El workspace
puede seguir compilando correctamente esa versión ya bloqueada.

Refrescar solo metadatos del registro reprodujo el fallo local sin cambiar
`Cargo.lock`:

```sh
cargo update --dry-run --package pin-project-lite
cargo test --locked --test cli
```

El test existente ahora copia el lock del workspace **solo a su proyecto temporal**
antes del check offline. Cargo sigue comprobando manifiesto y aplicación generados;
sin sustituir dependencias, reintentar online, ignorar fallos ni cambiar el generador.
Valida compilación con el grafo realmente cacheado/verificado por el workspace,
no una resolución online limpia contra un registro mutable. Los locks raíz y
fuzz no cambian. El mismo test fallaba antes y pasa después con metadatos
refrescados. Las aplicaciones nuevas reales siguen resolviendo sus dependencias
en su primer build Cargo normal.

Ejecutar la suite CI existente sobre el head de la PR de consolidación: formato,
Clippy, tests workspace/núcleo, doctests, ejemplo de autoría, conformidad del
paquete extraído, Docker, WASM/Chromium, replay/smoke fuzz y docs bilingües.
Ambos workflows reconocen ahora la base #69 y la rama de consolidación para que
las PR apiladas no omitan esos jobs silenciosamente.

Los IDs de ejecución, conteos, artefactos y fallos del head exacto se registran
en #70 y en la PR de consolidación tras ejecutarlos. Este informe no convierte
un verde anterior en evidencia de un head nuevo. El host compartido denegó acceso
local a Docker; el build Docker de CI existente debe aportar esa evidencia.

## Orden de integración y decisiones restantes

Si se autoriza más adelante, integrar desde la base en el orden de la tabla y
después la PR de consolidación. Revisar head/base, checks y diff tras cada
integración; aquí no se autoriza estrategia de merge ni reescritura histórica.
Cambiar un head revisado invalida su evidencia exacta.

La implementación H3 sigue a #70 y a la aprobación de semántica de composición/sitio.
Los adaptadores H4 pueden avanzar junto a H3 tras su contrato y #70; ambos
consumen el mismo motor, no lenguajes paralelos. Su aceptación debe incluir una
website real de referencia y ejemplos web/API de extremo a extremo.

La paridad de ecosistema H5/H6 y la release H7 siguen siendo trabajos separados.
No se declara lista para publicación la website, crate, soporte móvil ni migración.
