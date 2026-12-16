# Inicio rápido: disponible hoy

[Guía](index.md) | [English](../en/getting-started.md)

## Ejecutar el ejemplo HTTP Rust

Instalar rustup y Python 3 para las herramientas de documentación. Rustup
instala el toolchain fijado por el checkout. No se requiere Node.js ni npm.

```sh
git clone https://github.com/lnavarrocarter/fox-framework.git
cd fox-framework
```

Usar `main`, que incluye el motor y sus pruebas de conformidad. No hay
release Rust publicado en crates.io. Luego:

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

Se genera una aplicación HTTP Rust, **no un sitio `.fox`**: `src/lib.rs`
construye la app (`pub fn app`), `src/main.rs` la sirve y
`examples/fox-describe.rs` la describe para [`fox inspect`](inspect.md). La dependencia local
es necesaria hasta publicar esta versión del crate. No se sobrescriben
directorios existentes. Para sitios `.fox` usar los comandos explícitos
[`fox site new/build/preview`](sites.md), no `fox build` de primer nivel.

## Documentación y comprobaciones

Desde el checkout Fox:

```sh
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
rustup toolchain install nightly-2026-11-30 --profile minimal
python3 scripts/docs.py build
cargo test --doc --locked
```

Abrir `target/fox-website-source/dist/index.html` para landing, guías y API.
Python prepara entradas confiables y metadata pública; Fox renderiza todo.
No usa HTML rustdoc ni servicio Next.js. Los enlaces fijan el commit construido. Las páginas españolas
declaran su idioma y el selector de idioma conserva la página.
El ejemplo Rust del README tiene doctest; los ejemplos de plantillas ejecutables
y contratos compartidos tienen pruebas del motor real. Eso no implementa
automáticamente toda la sintaxis histórica propuesta.

Para comprobar Rust completo, ver [README](../../README.md). Para sitios,
empezar por [soporte implementado](sites.md) y [roadmap](roadmap.md).
Ver [comandos de preview de la website](examples.md#construir-esta-website-documental);
el despliegue público Pages sigue limitado a `main`, no al build de una PR.
