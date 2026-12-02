# Ejemplos ejecutables

[Guía](index.md) | [English](../en/examples.md)

Estos ejemplos usan el código Rust experimental, no un release de crates.io
ni la rama predeterminada TypeScript histórica. Sigue la
[guía de preparación](getting-started.md) antes de ejecutarlos.

## HTTP: un servidor al que puedes llamar

```sh
cargo run --locked --example hello
```

Desde otra terminal:

```sh
curl http://127.0.0.1:3000/health
curl http://127.0.0.1:3000/hello/Fox
```

El [código](../../examples/hello.rs) muestra routing, middleware y apagado
ordenado. Inicia un servidor HTTP local; detener con Ctrl-C.
No renderiza una website `.fox`.

## Plantillas: datos humanos y generados simulados

```sh
cargo run --locked --example marketing
```

El [código](../../examples/marketing.rs) registra un esquema cerrado `Page` y
`text.upper`, compila una plantilla, exporta su contrato de generación e imprime
dos documentos HTML completos. Datos humanos y JSON generado simulado usan el
mismo renderer. El comando no llama a modelos/red, no escribe una website
ni inicia un servidor de preview.

## Comprobar el comportamiento

El [ejemplo web/API](../../examples/web_api.rs) añade render HTTP Fox real,
JSON tipado y OpenAPI montado explícitamente:

```sh
cargo run --locked --example web_api
```

Ver [adaptadores HTTP](http-adapters.md) y [comandos de sitios reales](sites.md).

```sh
cargo test --locked --test template
cargo test --locked --lib template::conformance -- --nocapture
cargo test --locked --doc
```

Ver [evidencia y exclusiones de conformidad](engine.md#contratos-compartidos-ejecutables).
El código ejecutable es la referencia de estos ejemplos; las muestras históricas
H1 no prometen que toda construcción propuesta esté implementada.

## Construir esta website documental

Para compilar `.fox` realmente dentro del navegador, seguir la
[guía del MVP WebAssembly](wasm.md). Esa demo usa el motor; esta website
documental ya renderiza todas sus páginas con Fox, sin aprobar un lanzamiento público.

```sh
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
python3 scripts/docs.py build
```

Instalar antes `nightly-2026-11-30` aislado para metadata de API pública.
Abrir `target/fox-website-source/dist/index.html` o previsualizar la publicación:

```sh
cargo run --locked --features site --bin fox -- site preview target/fox-website-source/fox.site.json
```

Visitar `http://127.0.0.1:4173/`. Detener con Ctrl-C.
Python 3/Git preparan entradas; Rust stable renderiza HTML Fox y nightly aislado
extrae metadata estructurada de API. No usa servicio Node ni HTML rustdoc.
Siguen abiertos los criterios de dispositivos reales y publicación.
