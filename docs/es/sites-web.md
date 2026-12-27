# Contrato aprobado H3/H4

[Guía](index.md) | [English](../en/sites-web.md)

## Estado y fronteras

**Contrato aprobado; la implementación está fusionada.**
Ver [composición](composition.md), [sitios](sites.md), [HTTP](http-adapters.md)
y [controles web](web-controls.md) para APIs ejecutables y limitaciones.
El propietario aprobó la propuesta con un cambio: la referencia API también
debe renderizarse con Fox, sin excepción de páginas rustdoc copiadas.
La composición vive en el motor compartido, idéntica en estático/HTTP/WASM.
[#70](https://github.com/lnavarrocarter/fox-framework/issues/70) y su
[informe de consolidación](stack-review.md) son requisito, no esta implementación.
No se autoriza merge, release ni despliegue público.

El evaluador sigue siendo puro. El host aporta fuentes de módulos revisadas,
schemas/helpers registrados y datos explícitos. Descubrir archivos, convertir
Markdown, HTTP, proxies, secretos e invocar modelos no son capacidades de plantillas.
No se añaden JavaScript general, imports dinámicos, componentes recursivos, valores
HTML crudos, consultas implícitas a red/datos, hidratación ni estado cliente.
La hidratación y el estado en el cliente se aceptaron después, aparte, como
[islas](islands.md) para H14 ([#166](https://github.com/lnavarrocarter/fox-framework/issues/166)),
todavía sin entregar; este contrato no cambia.

## H3-A: composición tipada

Añadir compilación de bundles junto a la API de fuente individual.
Conservar `Engine::compile`, sintaxis Input y comportamiento HTTP/CLI actuales.
Solo la compilación de bundles interpreta las directivas propuestas.
Exportar un identificador de lenguaje de composición e interfaces de módulos/slots;
no presentar gramática nueva como comportamiento existente `fox-0.1`.

Un bundle es un mapa inmutable explícito de IDs virtuales a fuentes UTF-8, con un
ID de entrada. Son nombres relativos ASCII en minúsculas como
`components/card.fox`, sin segmentos vacíos, punto, padre, absolutos ni backslash.
Son claves de registro, no instrucciones para leer archivos. `Use` nombra un ID
literal registrado; sin imports implícitos, escaneos ni selección dinámica.
Imports desconocidos y todo ciclo fallan antes de renderizar, incluso en ramas
no utilizadas. Máximo 128 módulos por bundle; los bytes de fuente suman todos
los módulos únicos alcanzables contra el techo del motor.

Ejemplo completo aprobado: `pages/home.fox` llama un layout de documento y pasa
records tipados a un fragmento. El host registra records cerrados `Page` y `Card`;
`Page` contiene `title: string` y `cards: Card[]`; `Card` contiene
`heading: string`. Los bloques `text` conservan el ejemplo normativo aprobado;
la compilación de bundles ya implementa esta gramática.

```text
Use::shell = "layouts/base.fox";
Use::card = "components/card.fox";
Input::title: string = () => data.title;

<fox:component name="shell" props='{"title": inputs.title}'>
  <fox:fill name="body">
    <section>
      <fox:each items="data.cards" as="card">
        <fox:component name="card" props='{"card": locals.card}'></fox:component>
      </fox:each>
    </section>
  </fox:fill>
</fox:component>
```

```text
Input::title: string;
Slot::body: flow;
<!DOCTYPE html>
<html lang="en">
  <head><meta charset="utf-8"><title>$title</title></head>
  <body><main><fox:slot name="body"></fox:slot></main></body>
</html>
```

```text
Fragment::flow;
Input::card: Card;
Input::heading: string = () => inputs.card.heading;
<article><h2>$heading</h2></article>
```

`Use`, `Fragment`, `Slot` e Inputs preceden el markup. `Fragment::flow` o
`Fragment::phrasing` declara su categoría. Una entrada/layout de documento produce
exactamente un documento HTML5; los fragmentos no adquieren wrappers html/head/body.
Un layout de documento solo puede llamarse como componente raíz único de la entrada.
Las comprobaciones estáticas de categoría/contexto rechazan anidaciones inválidas,
sin quitar wrappers ni concatenar strings HTML renderizados independientemente.

`props` es una expresión objeto con la gramática existente. Solo enlaza Inputs
externos del destino: fallan claves desconocidas/calculadas, tipos incorrectos
y omisión de requeridos; se conservan defaults literales y reglas opcional/null.
`data` es la raíz inmutable explícita del render, compartida entre módulos con el
mismo schema del motor. El hijo no ve implícitamente Inputs del padre.
Cada componente invocado evalúa sus cálculos una vez en el orden existente.

Los slots contienen nodos del compilador, nunca strings JSON ni HTML de helpers.
`Slot::body: flow` requiere un `fox:fill` correspondiente; `Slot::body?: flow`
admite ausencia y no emite contenido. Un fill explícito vacío es válido.
Fallan fills duplicados/desconocidos, categorías incompatibles y contenido fuera
de fills nombrados. Los fills conservan alcance léxico del llamador; el llamado
no puede inyectarles sus Inputs. Un slot se inserta una vez por instancia;
se rechazan múltiples puntos de inserción en este primer contrato.

`fox:each` acepta una expresión array, preserva su orden y crea un alias `locals`
léxico sin sombreado. No itera maps. Arrays opcionales/nullable requieren
coalescing explícito; arrays vacíos no generan hijos. Los locales no se convierten
en globals ni Inputs externos. `$name` sigue refiriendo Inputs; pasar locales
mediante props tipadas en vez de introducir interpolación sin revisar.

`<fox:if test="expression">...</fox:if>` solo acepta boolean; no implica truthiness,
sintaxis else ni recuperación de errores. Una rama falsa no invoca sus
componentes/helpers, pero se comprueban referencias, tipos y ciclos estáticamente.
Este primer contrato admite las construcciones solo en contenido flow/phrasing
normal, no en atributos, comentarios, RCDATA, tablas, select ni contextos
ejecutables/foráneos ya no admitidos. Se conserva la normalización HTML5 de tablas
ordinarias de las plantillas de fuente individual.

Componentes, fills, iteraciones y expresiones comparten presupuesto y cancelación.
Sin reiniciarlo por componente; cobrar antes de iterar, copiar, evaluar y emitir.
La profundidad incluye llamadas, loops, expresiones y HTML resultante.
Emitir HTML completo o fallo tipado, nunca salida parcial. Los diagnósticos de
bundles identifican módulo virtual y span UTF-8, sin rutas del host ni datos;
conservar la API de diagnóstico existente envolviéndola para la API de bundles.

## H3-B: sitio, build y preview explícitos

Comandos aprobados, disponibles con el feature explícito `site`:

```text
fox site new <directory>
fox site build <project>/fox.site.json
fox site preview <project>/fox.site.json
```

`fox new` sigue creando la app HTTP existente. El soporte de sitios es una feature
explícita del host; núcleo/WASM no adquieren dependencias de archivos/servidor.
Crear un proyecto nunca sobrescribe un directorio existente.

`fox.site.json` tiene `format_version` validado, un `data_type`, `records` cerrados,
lista explícita `templates`, `pages`, `assets` y `output`. Los descriptores de campos
contienen `type` con la gramática de tipos Fox ya aprobada y boolean opcional
`optional`; fallan claves de configuración desconocidas. El adaptador los lleva
a `Type`/`Field`/`Record`, no a un segundo lenguaje de validación.
Cada página nombra `route`, `template`, archivo JSON `data` y archivo JSON
`bindings` opcional. Omitir bindings significa objeto vacío, no datos inferidos.
Los assets mapean archivos a URLs explícitas; no existe copiar todo.

Rutas absolutas ASCII sin query, fragmento, percent escapes, backslashes ni
segmentos punto/vacíos interiores. `/` genera `index.html`, `/es/` genera
`es/index.html` y `/es/engine.html` genera `es/engine.html`. Detectar rutas duplicadas,
colisiones ruta/asset/salida y de case-fold ASCII antes de escribir.
Nunca cambiar silenciosamente rutas existentes ni enlaces entre idiomas.

Leer solo archivos regulares confinados mediante una capability de directorio
abierto; rechazar symlinks/especiales y escapes, incluso sustitución concurrente
de rutas. Congelar fuentes/datos/assets acotados antes de evaluar.
No afirmar confinamiento con canonicalize-then-open sin resolver su carrera.
Techos host por defecto: 1.024 archivos, 32 MiB de snapshot total de entrada y
64 MiB de publicación, además de límites del motor por entrada/render.
La configuración puede seleccionar otros techos finitos; validarlos antes de I/O.

Compilar en staging propio, validar todo el manifiesto y reemplazar únicamente
salida previamente propia cuyo inventario siga intacto. Archivos desconocidos,
modificados o salida existente arbitraria causan error explícito, no borrado
recursivo. Un fallo preserva la salida exitosa anterior; especificar/probar
recuperación ante interrupciones antes de habilitar reemplazo.

Publicar solo HTML generado y assets públicos enumerados. Nunca plantillas,
configuración, datos de build, archivos de entorno ni credenciales. Preview
sirve un manifiesto de publicación inmutable en loopback, no el directorio
del proyecto; sin listados, búsqueda arbitraria de rutas ni bind público por defecto.
No se exige watch/rebuild, hot reload ni caché incremental aquí.

## H3-C: website real de referencia

Migrar landing y guías ES/EN al pipeline Fox conservando contenido, navegación,
ejemplos y rutas actuales. La salida estática debe leerse sin JavaScript/WASM.
WASM sigue como playground/prueba de paridad opcional, no requisito del lector.

Markdown es documentación confiable del proyecto. Un conversor host de build
puede producir módulos de fragmentos equivalentes a fuente revisada que pasan
por el compilador compartido; debe escapar `$` literal, rechazar explícitamente
construcciones no admitidas y nunca convertir JSON externo en HTML confiable.
Generar la referencia API Rust pública desde metadatos estructurados del compilador
y renderizar también sus páginas mediante Fox; no copiar HTML rustdoc como atajo.
Preservar rutas/anchors públicos y distinguir contenido API generado de guías
manuales. No publicar elementos privados ni metadatos crudos de build.
Sin servicio Node necesario para build/producción. Las comprobaciones responsive
no sustituyen la aceptación móvil real pendiente.

## H4: alcance web/API completo

Las adiciones son APIs explícitas del adaptador servidor; rutas/middleware
actuales conservan comportamiento. Especificación/tests antes de cada bloque.

| Bloque | Contrato y aceptación aprobados |
| --- | --- |
| Render | Compilar bundles inmutables al iniciar; obtener request/datos en un provider host explícito. Render fuera del ejecutor async con permiso de concurrencia acotado retenido hasta finalizar. Descartar/agotar plazo cancela trabajo cooperativo; saturación devuelve 503, no cola ilimitada. Helpers nativos no cooperativos siguen sin interrupción forzada. HTML UTF-8 completo o error sanitizado, nunca salida parcial/diagnósticos privados. |
| Validación tipada | Reutilizar tipos cerrados registrados y validación pura del motor, no renders ficticios ni otro evaluador de schemas. Endpoints nuevos distinguen JSON malformado (400), media type no admitido (415) y estructura/tipos inválidos (422); `Request::json` conserva su 400 actual. Sin coerción; códigos estables sin valores enviados. Reglas de negocio explícitas en el host, no inferidas del schema. |
| Estáticos | Solo manifiestos públicos explícitos inmutables, compartidos con build/preview. MIME correcto, GET/HEAD, 404/405 y sin listados; rechazar traversal, separadores codificados, fuentes/secretos y symlinks fuera de raíz. Sin concatenar rutas de archivos por request. No se prometen rangos, compresión ni CDN. |
| CORS | Opt-in con allowlists exactas de orígenes/métodos/headers validadas al iniciar. Sin credenciales wildcard ni reflejar orígenes automáticamente; rechazar origen opaco `null` en esta versión. Respuestas/preflights permitidos combinan `Vary` apropiado. Origen/preflight rechazado devuelve 403; solicitudes sin Origin siguen normalmente. No es auth/CSRF. Desactivado no añade headers CORS. |
| Rate limiting | Token bucket opt-in por proceso e IP real del peer; ignorar headers de forwarding. Capacidad/recarga positivas finitas y registro acotado (4.096 claves por defecto). Al llenarse, rechazar claves nuevas con 503, sin omitir ni expulsar cuotas activas silenciosamente. Cuota agotada devuelve 429 con `Retry-After`. Reloj/claves deterministas en tests. Cuotas distribuidas/proxies confiables/identidades auth requieren política aparte. |
| OpenAPI | OpenAPI 3.1 determinista solo desde registros API documentados explícitos, usando los mismos tipos cerrados de validación. operation IDs únicos, parámetros correctos, schemas enlazados y respuestas declaradas; conflictos/metadatos no admitidos fallan al iniciar. No anunciar rutas normales como documentadas implícitamente. `/openapi.json` solo si se monta. Validar documento de ejemplo independientemente y contrastarlo con resultados HTTP reales. |
| Observabilidad | Contadores agregados acotados y eventos de finalización para casos normales/error/plazo/límite de cuerpo, también fuera de middleware. Eventos nuevos con método, patrón de ruta, status, duración e ID generado por servidor, no cuerpo/query/auth/IDs reenviados. Paths desconocidos comparten label finito; sin cardinalidad controlada por usuarios. Documentar aparte el logging explícito de errores de handlers existente. Sin instalar exporters/backends de telemetría implícitos. |

Orden explícito y probado: observabilidad alrededor de todo resultado de
transporte; después rate limiting opt-in, CORS, validación y handler.
Preflights y rechazos de aplicación cuentan para cuotas habilitadas.
Límites de cuerpo/headers/plazo siguen siendo controles de transporte, no
atribuidos falsamente al middleware. Security headers no son TLS/auth/CORS/CSRF.

## Verificación y gates de finalización

Añadir fixtures compartidos de ciclos, props/slots/alcances, Missing/null,
iteración ordenada/vacía, ramas omitidas, HTML/URLs contextuales, presupuestos
agregados, cancelación y atribución de fuente. Mismos bundles/datos en nativo y
WASM, incluidos errores y recuperación tras fallos.

H3 exige sitio real reproducible, tests de scaffold/build/preview end-to-end,
negativos de confinamiento/publicación y conservación de contenido bilingüe.
H4 exige ejemplos SSR/API/estáticos end-to-end para cada fila, aislamiento
concurrente, recuperación tras cancelación y defaults documentados.
Conservar CI de conformidad, paquete extraído, Docker, navegador, fuzz y docs.
Ningún hito se cierra porque exista su contrato, PR o prototipo.

Checkpoint aprobado para gramática, propiedad de salida y defaults H4, con el
requisito explícito de que las páginas API también usen Fox.
Implementar PR acotadas desde el motor hacia afuera, con adaptadores H3/H4 paralelos
solo cuando cumplan requisitos reales. Nada en esta propuesta autoriza merges.
