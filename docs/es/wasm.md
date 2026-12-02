# MVP WebAssembly para web y móvil

[Guía](index.md) | [English](../en/wasm.md)

Este prototipo experimental ejecuta el **motor Fox Rust real en un Worker del
navegador**, cargando un archivo `.fox` real y JSON explícito. No disfraza
renderizado de servidor como una demo de navegador. Tampoco es una app nativa
Android/iOS, renderer de widgets nativos, SDK estable ni aprobación para publicar Fox.
Seguimiento: [#65](https://github.com/lnavarrocarter/fox-framework/issues/65).

## Arquitectura

La feature `server` del crate raíz sigue activa por defecto y conserva API HTTP
y CLI. Desactivar features por defecto permite usar el núcleo de plantillas
sin Hyper/Tokio/módulos de servidor. Compila para `wasm32-unknown-unknown`.

El [adaptador demo](../../crates/fox-wasm-demo/src/lib.rs) no publicado usa
wasm-bindgen y un esquema cerrado fijo `Page`: strings requeridos `title`,
`description`, `url`, y array de strings `features`. No registra helpers.
No se introduce una API general de registro de esquemas/plugins.

El [Worker](../../examples/wasm/worker.js) carga WASM y
[page.fox](../../examples/wasm/page.fox), compila una vez por Worker y reutiliza
el plan con renders independientes. En el navegador se editan datos, no la
plantilla. El motor exporta su contrato y devuelve HTML completo o diagnóstico
tipado. No llama a proveedores IA, filesystem ni API de render remoto.

El [host](../../examples/wasm/app.js) muestra el resultado en un iframe sandbox
sin permisos de scripts. Las plantillas requieren revisión: **compilar no
sanitiza**, y sandbox no equivale a bloquear toda red.
Plantillas, esquemas y datos del navegador son visibles al cliente; no incluir secretos.

## Construir y ejecutar

Requisitos: toolchain Rust fijado y Python 3.11+, desde el checkout revisado
de implementación apilada:

```sh
rustup target add wasm32-unknown-unknown
```

Instalar la versión exacta de CLI de bindings elegida por `Cargo.lock`:

```sh
version=$(python3 -c 'import tomllib; print(next(p["version"] for p in tomllib.load(open("Cargo.lock", "rb"))["package"] if p["name"] == "wasm-bindgen"))')
cargo install wasm-bindgen-cli --version "$version" --locked
python3 scripts/wasm.py build
python3 -m http.server 8000 --bind 127.0.0.1 --directory target/wasm-demo
```

Visitar `http://127.0.0.1:8000/`. Detener con Ctrl-C. Abrir `index.html`
directamente con `file://` no proporciona el entorno de módulos/Worker.
El servidor solo entrega archivos estáticos. No es un CLI `fox preview`.
WASM/JavaScript se ejecutan en el navegador; Node no es dependencia de producción.

El builder genera bindings WASM, copia la demo estática y produce
`native.json`/`native.html` ejecutando el mismo adaptador de forma nativa.
Informa el tamaño WASM real sin comprimir. El primer build local midió 1.371.373
bytes; es una medición de ese build, no garantía de transferencia o rendimiento
móvil. No se afirma benchmark de memoria/latencia ni soporte mínimo de dispositivos.

## Validación y controles

Para prueba automatizada de navegador, instalar Chromium y Node 22+ para el runner:

```sh
cargo test --workspace --all-targets --locked
cargo test -p fox-framework --no-default-features --lib --test template --locked
cargo check --lib --locked --no-default-features --target wasm32-unknown-unknown
node scripts/test_wasm.mjs
```

Usar `CHROME_BIN` si el ejecutable no se llama `chromium`.
El runner crea y limpia su navegador/servidor/perfil temporales.
Comprueba igualdad de bytes HTML nativo/WASM, carga real de plantilla/WASM,
contrato exportado, escape, fallback Missing, errores tipados, límite JSON crudo,
recuperación y cancelación/recreación del Worker. El servidor de prueba solo
lee archivos estáticos y verifica que no se solicite un POST a un backend.
Las capturas quedan en `target/wasm-demo`.

Siguen aplicándose límites de trabajo/valores/salida/profundidad del núcleo.
El adaptador también rechaza JSON crudo mayor de 1 MiB **antes de decodificar**.
Son límites lógicos, no un techo rígido de memoria lineal WASM o buffers del host.

El host puede terminar y recrear su Worker. También solicita terminarlo tras
un plazo de 15 segundos cuando se ejecuta su event loop. Es un mecanismo
distinto del flag cooperativo Rust: no demuestra que un mensaje JavaScript
del mismo hilo interrumpa WASM síncrono ni garantiza tiempo real.

## Aceptación móvil todavía pendiente

Se prueba Chromium de escritorio y viewport móvil emulado de 390px. Este último
comprueba el layout del host y una página de referencia nativa con bytes
idénticos al resultado WASM, incluido texto UTF-8. **No es una prueba Android/iOS real.**

El propietario seleccionó **Safari en iPhone físico y Chrome en Android físico**,
no apps nativas ni WebViews. Usar el artefacto con fixtures públicos y su
[procedimiento bilingüe de aceptación física](mobile-acceptance.md).
Resultados automáticos y declaraciones físicas/tacto/teclado son independientes;
ambos informes requieren revisión del propietario. El smoke de escritorio no
completa H7.
Todavía no existen bindings nativos, empaquetado de apps, caché offline ni
capacidades del SO. La guía/API bilingüe ya se renderiza con Fox y el motor
compartido, con tooling Python/rustdoc; ver [sitios](sites.md).
Ni esa migración ni este MVP autorizan publicación.
