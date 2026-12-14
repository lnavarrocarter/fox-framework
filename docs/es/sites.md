# Sitios Fox reales

[Guía](index.md) | [English](../en/sites.md)

Implementado en la rama H3/H4 sin fusionar, no publicado en crates.io. El host
usa el [motor compartido de composición](composition.md), no otro lenguaje.
El feature `site` es explícito e incluye `server`. Core-only/WASM no incorpora
dependencias del sistema de archivos.

## Crear, construir y previsualizar

```sh
cargo run --locked --features site --bin fox -- site new ../my-site
cargo run --locked --features site --bin fox -- site build ../my-site/fox.site.json
cargo run --locked --features site --bin fox -- site preview ../my-site/fox.site.json
```

Abrir `http://127.0.0.1:4173/`; detener con Ctrl-C. Preview acepta
`--addr 127.0.0.1:0` para asignar puerto y rechaza binds fuera de loopback.
Sirve una publicación inmutable en memoria, no archivos elegidos por requests.
`/index.html` recibe un alias `/` de preview cuando no hay `/` explícito.
Preview aplica las mismas reglas de rutas que build, así que sirve toda ruta
que build acepta.
`fox new` continúa generando la aplicación HTTP original.

El sitio generado contiene documento, fragmento tipado, JSON y CSS.
Build escribe `dist/index.html` y la hoja de estilos explícita; no requiere
JavaScript en ejecución. La creación rechaza directorios existentes.

## Manifiesto explícito

```json
{
  "format_version": 1,
  "data_type": "Page",
  "records": {"Page": {"title": {"type": "string"}}},
  "templates": {"page.fox": "templates/page.fox"},
  "pages": [{
    "route": "/en/index.html",
    "template": "page.fox",
    "data": "data/page.json",
    "modules": {"content.fox": {"markdown": "guides/page.md"}}
  }],
  "assets": [{"route": "/site.css", "source": "assets/site.css"}],
  "output": "dist"
}
```

Los campos usan la gramática de tipos Fox; `optional: true` diferencia ausencia
de null. `bindings` opcional nombra un JSON; al omitirlo se usa `{}`.
Un módulo es un archivo fuente `.fox` o el descriptor Markdown explícito.
Los módulos de página no pueden ocultar IDs comunes. Claves desconocidas fallan.

Las rutas de archivos son ASCII relativas al proyecto: hasta 4.096 bytes y
64 segmentos de hasta 255 bytes. Se rechazan rutas absolutas, puntos, padres,
segmentos vacíos, barras invertidas, symlinks y archivos especiales.
El host abre una capability de directorio y handles no-follow, incluidos
directorios intermedios. Los bytes capturados son inmutables durante render;
no es un snapshot transaccional de fuentes editadas concurrentemente ni
aislamiento frente al propietario confiable del filesystem del host.

Las URLs son rutas absolutas ASCII válidas, sin escapes porcentuales, query
fragmento, `:` ni `*`. `/` corresponde a `index.html`, `/en/` a
`en/index.html`. Una página o asset HTML cuyo último segmento no tiene extensión,
como `/about`, escribe `about/index.html`, para que los hosts estáticos lo sirvan
como HTML y no como descarga sin extensión; los demás archivos conservan su ruta.
Duplicados, conflictos archivo/ancestro y colisiones por mayúsculas ASCII fallan
antes de publicar. `output` es un directorio no oculto directamente bajo el proyecto.

`limits` por defecto: 1.024 archivos distintos de entrada/publicación,
32 MiB de entradas crudas incluido el manifiesto y 64 MiB de HTML/assets.
`files` debe estar en 1..=16.384; los bytes positivos deben ser menores que
`isize::MAX`. El manifiesto tiene techo inicial de 32 MiB. Cada compilación/render
conserva los límites de fuente/datos/salida/trabajo/profundidad del motor.
Son límites lógicos, no topes de RAM. Al reducirlos, también deben permitir
comprobar la publicación anterior.

## Propiedad y errores

Build captura todas las entradas configuradas antes de evaluar, renderiza todas
las páginas y luego prepara staging. El inventario SHA-256 `.fox-output.json`
dentro de la salida detecta modificaciones accidentales; es metadata interna
del host, no asset público ni autenticación. El manifiesto HTTP inmutable no lo sirve.

La sustitución rechaza directorios ajenos, archivos modificados, symlinks y
entradas desconocidas. Un lock consultivo rechaza escritores Fox concurrentes.
Un journal acotado recupera interrupciones de proceso antes/después de ambos
renames, incluida la primera construcción. Directorios de recuperación
desconocidos/modificados se conservan y reportan, no se borran.
Un journal malformado requiere inspección. Un fallo al escribir staging limpia
el directorio staging creado por esa construcción.

Es staging con rollback/recuperación, **no intercambio atómico ante cortes
eléctricos**: lectores del filesystem pueden ver un intervalo entre renames.
Preview sirve su snapshot inmutable, independientemente de ese intervalo.
No implementa watch/rebuild, hot reload ni caché incremental.

Solo HTML generado y assets declarados entran en el manifiesto público.
Se rechazan nombres de fuentes/configuración/ocultos/credenciales; no es un
detector de secretos del contenido arbitrario que el autor declara público.
Un servidor externo de filesystem también debe bloquear dotfiles internos.

## Documentación y API mediante Fox

```sh
rustup toolchain install nightly-2026-11-30 --profile minimal
python3 scripts/docs.py build
cargo run --locked --features site --bin fox -- site preview target/fox-website-source/fox.site.json
```

El helper Python estándar prepara Markdown confiable y metadata pública de API;
el compilador Rust genera con Fox la landing, guías ES/EN y HTML de referencia.
La salida final es `target/fox-website-source/dist`. No copia HTML rustdoc ni
publica metadata privada/cruda. Nightly aislado y fijado extrae metadata;
el runtime sigue usando stable.

Texto y código Markdown se convierten en Inputs literales tipados; conservan
`$name`, `{{legacy}}` y ejemplos `.fox` sin valores HTML crudos.
La fuente generada está acotada; IDs explícitos conservan anclas de API.
El propio Markdown es fuente confiable del autor, no sanitización de contenido
externo sin revisar.

Build y comprobaciones responsive Chromium no autorizan despliegue ni sustituyen
aceptación Android/iOS real. Revisión, fusión, release estable y publicación
siguen siendo decisiones separadas del propietario.
