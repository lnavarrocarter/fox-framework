# Inicio rápido: disponible hoy

[Guía](index.md) | [English](../en/getting-started.md)

## Ejecutar el ejemplo HTTP Rust

Instalar rustup y Python 3 para las herramientas de documentación. Rustup
instala el toolchain fijado por el checkout. No se requiere Node.js ni npm.

```sh
git clone https://github.com/lnavarrocarter/fox-framework.git
cd fox-framework
```

Antes de fusionar los PRs de Rust/documentación, seleccionar `docs/h1-fox-contract`.
Después de fusionarlos, usar `main`. A continuación:

```sh
cargo run --locked --example hello
```

Desde otra terminal:

```sh
curl http://127.0.0.1:3000/health
curl http://127.0.0.1:3000/hello/Fox
```

`FOX_ADDR` modifica la dirección realmente enlazada. Ctrl-C solicita el apagado
ordenado. El [código del ejemplo](../../examples/hello.rs) demuestra configuración
independiente, disponibilidad explícita, rutas JSON y middleware.

## Generar una aplicación HTTP

```sh
cargo run --locked --bin fox -- new ../my-app --framework-path .
cd ../my-app
cargo run
```

Se genera una aplicación HTTP Rust, **no un sitio `.fox`**. La dependencia local
es necesaria hasta publicar esta versión del crate. No se sobrescriben
directorios existentes. `fox build`, `fox preview` y generadores de plantillas
están planificados; no son comandos disponibles.

## Documentación y comprobaciones

Desde el checkout Fox:

```sh
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
python3 scripts/docs.py build
cargo test --doc --locked
```

Abrir `target/doc/index.html` para navegar por las guías bilingües y la API.
El builder utiliza rustdoc para Markdown, no Next.js. El ejemplo Rust del
README se verifica como doctest. Los ejemplos `.fox` propuestos no pueden
ejecutarse ni verificarse con el motor actual.

Para comprobar Rust completo, ver [README](../../README.md). Para futuros
sitios, empezar por [el contrato](fox-language.md) y [roadmap](roadmap.md),
no por un comando no soportado.
