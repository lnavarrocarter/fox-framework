# Inicio rápido: disponible hoy

[Guía](index.md) | [English](../en/getting-started.md)

## Ejecutar el ejemplo HTTP Rust

Instalar rustup y Python 3 para las herramientas de documentación. Rustup
instala el toolchain fijado por el checkout. No se requiere Node.js ni npm.

```sh
git clone https://github.com/lnavarrocarter/fox-framework.git
cd fox-framework
```

Antes de fusionar los PRs apilados de Rust/website, usar la rama de la website,
que incluye el motor y sus pruebas de conformidad:

```sh
git switch docs/bilingual-website
```

Después de fusionar esos PRs, usar `main`. No hay release Rust publicado. Luego:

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

Abrir `target/doc/index.html` para landing, guías, ejemplos y API bilingües.
El builder usa rustdoc para Markdown y CSS local, no Next.js ni Fox.
Los enlaces a fuentes se fijan al commit Git construido. Las páginas españolas
declaran su idioma y el selector de idioma conserva la página.
El ejemplo Rust del README tiene doctest; los ejemplos de plantillas ejecutables
y contratos compartidos tienen pruebas del motor real. Eso no implementa
automáticamente toda la sintaxis histórica propuesta.

Para comprobar Rust completo, ver [README](../../README.md). Para futuros
sitios, empezar por [el contrato](fox-language.md) y [roadmap](roadmap.md),
no por un comando no soportado. Ver [comandos de preview de la website](examples.md#construir-esta-website-documental);
el despliegue público Pages sigue limitado a `main`, no al build de una PR.
