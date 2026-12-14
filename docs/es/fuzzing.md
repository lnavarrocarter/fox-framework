# Fuzzing acotado del motor

[Guía](index.md) | [English](../en/fuzzing.md)

La [tarea #68](https://github.com/lnavarrocarter/fox-framework/issues/68) añade
targets libFuzzer guiados por cobertura después de las
[pruebas dirigidas de esquema/fronteras](engine.md). Es una campaña nativa
breve, no conformidad exhaustiva, certificación de seguridad ni benchmark.

## Targets e invariantes

El [workspace de fuzzing](../../fuzz/Cargo.toml) no publicable depende del
motor real con `default-features = false`. Su lockfile y nightly separados
no cambian el toolchain estable, dependencias de producción ni paquete
publicable del workspace principal.

| Target | Entrada mutada | Comportamiento ejecutado |
| --- | --- | --- |
| `compile` | Hasta 16 KiB de `.fox` UTF-8; se filtra UTF-8 inválido | Parseo/tipado/compilación HTML reales, luego render cuando compila |
| `render` | Hasta 16 KiB de JSON con `data`, `bindings` y `mode` unsigned | Validación, cálculos, helper, URLs/HTML y controles por render de una plantilla fija revisada |

Se filtra JSON que no decodifica o no contiene el sobre del harness.
Los sobres válidos pueden contener valores inválidos para el motor: llegan
al validador real y deben producir diagnósticos, no reemplazarse en silencio.
`mode % 6` selecciona límites normales, entrada/salida/trabajo/profundidad
reducidos o cancelación previa. El único helper es un echo string puro,
tipado, cooperativo y exclusivo de pruebas; sin adaptador HTTP/modelos/host.

Se comprueba ausencia de panic/fallo del sanitizer, spans dentro de la fuente
UTF-8 original, salida acotada, resultados idénticos al repetir renders y
baseline sin cambios después de errores o controles reducidos sobre el mismo
plan. El target render también exige éxito del baseline válido. No se
implementa un segundo evaluador ni se afirma seguridad de HTML de autor.

## Reproducir en Linux x86_64

Desde la raíz del repositorio, con los prerrequisitos Rust habituales:

```sh
cargo install cargo-fuzz --version 0.13.2 --locked
(cd fuzz && rustup show)
python3 scripts/fuzz.py replay
python3 scripts/fuzz.py smoke
```

`fuzz/rust-toolchain.toml` fija nightly, rustfmt, Clippy y rust-src.
El [runner](../../scripts/fuzz.py) comprueba la versión del CLI, construye ambos
targets con AddressSanitizer y biblioteca estándar instrumentada, y rechaza
cambios inesperados en cualquiera de los dos lockfiles versionados.

`replay` ejecuta las seis fuentes y once sobres de render revisados sin
mutación: **replay por sí solo no es fuzzing**. `smoke` reproduce primero
esas semillas y después ejecuta mutaciones guiadas por cobertura con el
[diccionario](../../fuzz/fox.dict).

Cada target termina al llegar a 100.000 ejecuciones o aproximadamente 20
segundos, lo que ocurra primero. libFuzzer recibe además timeout de 5 segundos
por entrada y umbral RSS de 1.024 MiB. El runner tiene deadlines de proceso
separados y limita el build a dos jobs. Son controles del proceso de pruebas,
no cuotas rígidas de memoria de producción, sandbox nativo ni garantías de
tiempo real. Los techos del motor de prueba son fuente 16 KiB, entrada lógica
64 KiB, salida 32 KiB, profundidad 32 y 200.000 unidades de trabajo.

## Evidencia y fallos

Logs, metadatos, corpus de mutaciones acumulado y artefactos de fallo quedan
en `target/fuzz-results`; el corpus revisado no cambia. Los metadatos registran
revisión de fuente, estado dirty, toolchain y configuración de campaña.
Una nueva ejecución continúa desde las mutaciones locales acumuladas.
CI parte de checkout nuevo y sube `fox-engine-fuzz` incluso ante fallos.
Los conteos incluyen entradas filtradas: **no cuentan compilaciones/renders
exitosos**, casos semánticos distintos ni porcentajes de cobertura.

Ante un crash, conservar log y entrada, reproducir el artefacto con el mismo
target/toolchain, minimizar con `cargo fuzz tmin` y añadir regresión enfocada
al suite estable y corpus. No capturar panics, debilitar invariantes ni
descartar entradas fallidas solo para obtener campaña verde.
Por ejemplo, el binario `compile` construido acepta un archivo guardado:

```sh
target/fuzz/x86_64-unknown-linux-gnu/release/compile target/fuzz-results/compile/artifacts/crash-REPLACE
```

El primer smoke local terminó sin crashes ni fallos de invariantes.
La observación se limita a ese corpus, configuración y duración.
Campañas largas, otras plataformas/sanitizers, ecosistemas generales de
helpers y fuzzing móvil/navegador quedan fuera de esta entrega. Aprobar el
smoke no publica ni despliega y no significa H2 completo.
