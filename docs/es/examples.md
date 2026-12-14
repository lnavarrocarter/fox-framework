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
documental sigue usando Python/rustdoc y no está aprobada para lanzar el producto.

```sh
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
python3 scripts/docs.py build
```

Abrir `target/doc/index.html` o servir el directorio generado localmente:

```sh
python3 -m http.server 8000 --bind 127.0.0.1 --directory target/doc
```

Visitar `http://127.0.0.1:8000/`. Detener con Ctrl-C.
Es el servidor estático local de Python, **no un comando `fox preview` implementado**.
La website requiere Python 3, Git y el toolchain Rust fijado, no Node.js.
Es un sitio provisional Python/rustdoc; migrarlo a Fox corresponde a H3.
