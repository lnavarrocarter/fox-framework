# ADR: islas interactivas hidratadas con WASM

[Guía](index.md) | [English](../en/islands.md)

**Estado:** aceptado por el propietario el 2026-12-27
([#166](https://github.com/lnavarrocarter/fox-framework/issues/166), milestone H14,
revisado en [#167](https://github.com/lnavarrocarter/fox-framework/pull/167)),
con las respuestas recogidas en [Decisiones del propietario](#decisiones-del-propietario).
**Nada de esto está implementado.** La etapa I1 empieza después de
[#147](https://github.com/lnavarrocarter/fox-framework/issues/147); cada etapa
será su propio issue. Los números de diagnóstico se asignan cuando entra cada
código.

## Contexto

Fox genera HTML completo en el servidor ([adaptadores HTTP](http-adapters.md))
o al compilar ([sitios](sites.md)), a partir de módulos `.fox` tipados
([composición](composition.md)). Las páginas no tienen comportamiento en el
cliente: el motor rechaza `<script>`, los atributos `on*` dinámicos y otros
contextos ejecutables ([motor](engine.md)), y la [visión](vision.md) no
prometía hidratación. La [prueba WASM](wasm.md) ya ejecuta el mismo motor en
un Worker del navegador y comprueba que su salida es idéntica, byte a byte, a
la del render nativo.

Fox existe para que personas y modelos lean y verifiquen el código de la
misma manera. Por eso la interactividad tiene que declararse en la plantilla,
con tipos y límites, visible para `fox check`, `fox inspect` y `fox mcp`, y
con una única forma evidente de escribirla.

## Opciones

| Opción | Cómo funciona | Encaje |
| --- | --- | --- |
| **A. Islas hidratadas con WASM** | La página sigue siendo HTML del servidor; las regiones marcadas como islas las vuelve a generar el motor Fox en WASM y se actualizan tras acciones tipadas. | Elegida. Un lenguaje y un motor a ambos lados; estado, eventos y acciones son declaraciones que las herramientas pueden comprobar. |
| B. Hidratación de la página completa | Un runtime de cliente se adueña de todo el documento. | Rechazada: envía el plan y los datos de cada página, hace depender de JavaScript el contenido estático y amplía la superficie sin ganar nada en páginas casi estáticas. |
| C. Fragmentos de servidor (estilo htmx) | Unos atributos lanzan peticiones cuyo HTML sustituye partes de la página. | Rechazada como modelo base: cada interacción es un viaje de red, necesita rutas por fragmento, CSRF y manejo de errores, y no sirve para sitios estáticos. Una etapa de red posterior podrá devolver datos tipados a una isla. |
| D. Enviar componentes JavaScript | Los autores escriben JS (o un framework) junto a las plantillas. | Rechazada: el JavaScript libre es justo lo que Fox deja fuera; no se puede comprobar contra los records `.fox` ni describir con `fox inspect`. |

## Decisión

1. Una isla es un **módulo** cuya cabecera dice `Island::flow;` o
   `Island::phrasing;`. Una página la coloca con `<fox:island>`; nada más se
   hidrata.
2. El estado de la isla es un conjunto cerrado de campos `State::` tipados.
   Los eventos son un conjunto cerrado de atributos `fox:on-*` y `fox:bind`.
   Ejecutan declaraciones `Action::` con nombre, hechas de cuatro operaciones
   puras que evalúa el motor, seguidas de un nuevo render de esa isla y nada
   más.
3. El servidor serializa solo los Inputs externos declarados de la isla (sus
   props), en un bloque JSON versionado. El estado se recalcula a partir de
   ellos.
4. Los planes de las islas se **precompilan** al compilar o al arrancar. El
   navegador recibe un cargador, un runtime `.wasm` sin el compilador y un
   archivo de planes.
5. La hidratación genera la isla en WASM y exige que el resultado coincida
   estructuralmente con el DOM del servidor. Si no coincide, el HTML del servidor queda en su sitio,
   inerte, con un código estable. Las actualizaciones usan un morph posicional
   del subárbol de la isla.
6. Red, temporizadores, comunicación entre islas, helpers y URL dinámicas
   dentro de islas quedan para etapas posteriores. El acceso directo al DOM no
   se ofrece nunca.

## 1. Sintaxis de las islas

Un módulo isla usa las reglas de cabecera existentes. `Island::` sustituye a
`Fragment::` (un módulo tiene uno u otro) e indica la categoría de su único
elemento raíz.

```text
Island::flow;
Input::label: string;
Input::start: number = 0;
State::count: number = () => inputs.start;
Action::increment = set(state.count, state.count + 1);
Action::reset = set(state.count, inputs.start);
<div class="counter">
  <p>$label: $count</p>
  <button type="button" fox:on-click="increment">Add one</button>
  <button type="button" fox:on-click="reset">Reset</button>
</div>
```

- Los **Inputs** conservan su significado. Los Inputs externos son las props
  de la isla y sus únicos datos serializados. Los Inputs calculados se
  recalculan en cada render de la isla y pueden leer `inputs` y `state`.
- Los campos **State** usan la forma de declaración de `Input::` con la paleta
  de tipos aprobada, records incluidos. El inicializador es un literal o una
  flecha que solo lee Inputs **externos**. Los Inputs calculados pueden leer
  `state`, así que un inicializador de estado que leyera uno podría formar un
  ciclo; eso es un error. No se admite `?`: el estado siempre existe.
  Los nombres de State e Input comparten un mismo espacio, así que `$count`
  interpola un campo de estado.
- Los campos de estado forman el record de estado cerrado de la isla.
  `contract()` lo exporta como JSON Schema junto al schema de las props.
- El marcado tiene exactamente un elemento raíz, fuera de cualquier control.

Una página o un layout colocan las islas. `name` es un alias `Use` de un
módulo isla, `props` sigue las reglas de `fox:component` y `load` es
obligatorio:

```text
Use::shell = "layout.fox";
Use::counter = "islands/counter.fox";
Use::todos = "islands/todos.fox";
Input::title: string = () => data.title;
<fox:component name="shell" props='{"title": inputs.title}'>
  <fox:fill name="body">
    <h1>$title</h1>
    <fox:island name="counter" props='{"label": "Clicks", "start": 0}' load="visible"></fox:island>
    <fox:island name="todos" props='{"title": "Shopping", "items": data.items}' load="interaction"></fox:island>
  </fox:fill>
</fox:component>
```

El layout del documento indica dónde va el cargador, una sola vez, como hijo
directo de `body`. No emite nada cuando la página no genera ninguna isla:

```text
Input::title: string;
Slot::body: flow;
<!DOCTYPE html>
<html lang="en">
  <head><meta charset="utf-8"><title>$title</title></head>
  <body>
    <main><fox:slot name="body"></fox:slot></main>
    <fox:islands></fox:islands>
  </body>
</html>
```

**Reglas de anidamiento**, todas comprobadas al compilar, ramas omitidas
incluidas:

- `fox:island` puede aparecer en cualquier módulo que no sea isla, dentro de
  fills, `fox:if` y `fox:each` (una instancia por iteración). `fox:component`
  no puede llamar a un módulo isla, y `fox:island` no puede llamar a otra
  cosa.
- Las islas no se anidan: un módulo isla, y cada fragmento que use, no pueden
  contener `fox:island`.
- Una isla puede llamar a fragmentos normales con `fox:component`. Se compilan
  dentro de su plan, reciben valores por props y no pueden llevar atributos de
  eventos: todos los enlaces de una isla están en su propio archivo.
- Los módulos isla no declaran `Slot::` y `fox:island` no admite fills. Un
  fill pertenece al ámbito de quien llama, que el cliente no tiene.
- Los módulos isla no pueden leer `data`, llamar a helpers (los helpers
  nativos de Rust no existen en el navegador) ni interpolar `href`/`src`
  dinámicos (validar URL añadiría el crate `url` al runtime; ver mediciones).
- Las comprobaciones existentes de categoría y de
  `nested_interactive_content` tratan una isla como un componente.
- Un bundle que usa cualquier directiva nueva de este ADR (`Island::`,
  `State::`, `Action::`, `fox:island`, `fox:on-*`, `fox:bind`,
  `<fox:islands>` o `fox:each index`) informa `fox-composition-0.2`. Los
  bundles que no usan ninguna directiva nueva se comportan exactamente como
  `fox-composition-0.1`.

## 2. Eventos

El conjunto es cerrado. Cada enlace es un atributo sobre un elemento normal
del módulo isla:

| Atributo | Se admite en | Comportamiento |
| --- | --- | --- |
| `fox:on-click` | `button type="button"` | Ejecuta la acción |
| `fox:on-submit` | `form` | Evita el envío nativo y ejecuta la acción |
| `fox:on-input` | `input` (tipos de texto), `textarea` | Ejecuta la acción después de actualizar un `fox:bind`, si lo hay |
| `fox:on-change` | `input`, `select`, `textarea` | Ejecuta la acción después de actualizar un `fox:bind`, si lo hay |
| `fox:bind` | `input` de tipo text, search, email, url o tel, `textarea`, `select` (un campo `string`); `input type="checkbox"` (un campo `boolean`); `input type="number"` (un campo `number \| null`: una entrada vacía o inválida es `null`) | Escribe el valor del control en el campo y vuelve a generar la isla |

El valor es el nombre de una acción, con argumentos si los necesita:
`fox:on-click="remove(locals.i)"`. Los argumentos son expresiones normales,
comprobadas contra los tipos de los parámetros de la acción y evaluadas al
generar. Un control enlazado recibe su `value` (o `checked`) del campo;
escribir además ese atributo es un error. Teclado, puntero, foco y otros
eventos no están en el primer conjunto.

**Cómo pasan los rechazos HTML.** Los atributos `fox:` son directivas del
compilador, no salida. El compilador analiza su valor con el parser de
expresiones (`$` y el texto libre son errores) y los elimina. En su lugar el
elemento recibe un único atributo `data-fox-h="<n>"` generado por el motor, un
número de handler en orden de render. Así la salida nunca contiene un
atributo `on*` ni texto del autor en un contexto de evento. Los rechazos
existentes no cambian y se añaden dos: un atributo `on*` estático dentro de
una isla es un error (esquivaría el modelo y rompería la CSP de abajo), y se
reservan algunos atributos `data-fox-*` escritos por el autor. Dentro de un
módulo isla, y de los fragmentos que use, se reserva cualquier `data-fox-*`.
En los demás módulos de un bundle que usa islas se reserva cada atributo que
el motor emite o el cargador lee: `data-fox-island`, `data-fox-load`,
`data-fox-island-state`, `data-fox-h`, `data-fox-state`, `data-fox-wasm` y
`data-fox-plans`. Así el marcado no puede falsificar la raíz de una isla ni
una URL del runtime. En el resto, los atributos `data-fox-*` del autor siguen
permitidos; un `<div data-fox-theme="dark">` existente no se ve afectado, y
los bundles que no usan ninguna directiva nueva se comportan exactamente como
`fox-composition-0.1`.

## 3. Acciones

Una acción es una declaración con nombre y tipos en la cabecera de la isla.
Es una lista de pasos separados por comas, con cuatro operaciones:

| Operación | Requiere | Efecto |
| --- | --- | --- |
| `set(state.f, value)` | `value` tiene el tipo de `f` | Sustituye el campo |
| `toggle(state.f)` | `f: boolean` | Lo niega |
| `append(state.f, value)` | `f: T[]`, `value: T` | Añade al final |
| `remove(state.f, index)` | `f: T[]`, `index: number` | Quita un elemento; un índice no entero o fuera de rango hace fallar la acción |

Incrementar es `set(state.count, state.count + 1)`: el `+` existente ya lo
hace, así que no hay una segunda forma. Los parámetros se declaran como
Inputs sin valor por defecto y se leen con `params`:

```text
Island::flow;
Use::item = "components/item.fox";
Input::title: string;
Input::items: string[];
State::todos: string[] = () => inputs.items;
State::draft: string = "";
Action::add = append(state.todos, state.draft), set(state.draft, "");
Action::remove(index: number) = remove(state.todos, params.index);
<section class="todos">
  <h2>$title</h2>
  <form fox:on-submit="add">
    <label>New item <input type="text" fox:bind="state.draft"></label>
    <button type="submit">Add</button>
  </form>
  <div class="items">
    <fox:each items="state.todos" as="todo" index="i">
      <p>
        <fox:component name="item" props='{"text": locals.todo}'></fox:component>
        <button type="button" fox:on-click="remove(locals.i)">Remove</button>
      </p>
    </fox:each>
  </div>
</section>
```

```text
Fragment::phrasing;
Input::text: string;
<span>$text</span>
```

`index="i"` es un atributo nuevo de `fox:each`, en cualquier bundle y no solo
en islas: un local `number` que no oculta otros nombres, con la posición
contada desde cero. Como cualquier directiva nueva, usarlo hace que el bundle
sea `fox-composition-0.2`.

**Semántica.** Cada valor de una acción se evalúa contra el estado *anterior*
a la acción (una instantánea); después se aplican todas las escrituras a la
vez y la isla se vuelve a generar una vez. Un **conflicto** son dos
escrituras al mismo campo dentro de una acción, y es un error de compilación.
Un enlace no es una escritura de la acción: una acción puede escribir un
campo que enlaza un control, como `add` vacía `state.draft`. Cuando un mismo
evento actualiza un enlace y ejecuta una acción, primero se aplica el valor
enlazado y después las escrituras de la acción, en el mismo render. Los destinos son campos de estado de primer nivel. El
estado nuevo debe cumplir los tipos declarados y el límite de tamaño de la
isla. Si algo falla (desbordamiento, índice inválido, límite) el estado no
cambia y el runtime informa el código. Las acciones no pueden leer el DOM, el
objeto del evento, el reloj, valores aleatorios ni la red.

**Se aplaza**, cada cosa a su propia etapa y anexo de diseño: destinos anidados
(`state.todos[i].done`), pasos condicionales (necesitan operadores de
comparación; v1 no tiene acciones condicionales ni `==`/`!=`), llamadas de red a
endpoints `JsonApi` tipados, temporizadores, comunicación entre islas y
helpers puros en WASM. El acceso directo al DOM y el JavaScript de usuario no
están previstos.

## 4. Datos del servidor al cliente

El servidor genera cada instancia como un componente normal, añade dos
atributos a su raíz y escribe un bloque de datos justo después:

```html
<div class="counter" data-fox-island="0" data-fox-load="visible">
  <p>Clicks: 0</p>
  <button type="button" data-fox-h="0">Add one</button>
  <button type="button" data-fox-h="1">Reset</button>
</div>
<script type="application/json" data-fox-island-state="0">{"format":"fox-island-state-1","module":"islands/counter.fox","plan":"5f0c2e91a7d4b3e8","load":"visible","inputs":{"label":"Clicks","start":0}}</script>
```

- `format` es el contrato versionado (`fox-island-state-1`). Su JSON Schema
  irá en `docs/contracts/` con la implementación.
- `plan` son los primeros 16 dígitos hexadecimales del SHA-256 del plan
  canónico de la isla, calculado por el host. El runtime lo compara y nunca
  calcula hashes.
- `inputs` contiene los Inputs **externos** ya resueltos y nada más. Los Inputs
  calculados y el estado se recalculan en el cliente a partir de ellos.
- Los números de instancia siguen el orden de render; la salida es
  determinista.
- Los **atributos raíz del motor** son un conjunto fijo y con nombre:
  `data-fox-island` (el número de instancia) y `data-fox-load` (copiado de
  `load`, que el bloque también lleva). Una única función compartida del motor
  los escribe, en el servidor y en el runtime, así que el render del runtime
  lleva en la raíz exactamente los atributos que escribió el servidor. El
  cargador solo añade `data-fox-state`.
- El serializador escapa `<`, `>`, `&`, U+2028 y U+2029 como escapes `\u`, de
  modo que el bloque no puede cerrar su elemento. Son datos inertes y, con la
  etiqueta del cargador de `<fox:islands>`, el único `<script>` que Fox
  emite; las plantillas de autor siguen sin poder escribir `<script>`.

**Límites** (aplicados al generar como códigos `resource_limit`):
64 KiB de props por bloque, 64 islas y 256 KiB de bloques por página. El
estado tiene su propio límite de 64 KiB. El servidor calcula el estado inicial
de cada isla al generarla (la genera de todos modos) y falla ahí con
`resource_limit.island_state_bytes`, así que toda isla que el servidor genera
también puede hidratarse. En ejecución, el mismo límite acota cada cambio de
estado: una acción que lo superaría falla con `island_action_failed`, para que
`append` no crezca sin límite.

**Nunca se serializa** lo que no sea un Input externo de la isla. Las islas no
pueden leer `data`, así que los datos de la petición, las sesiones, la
configuración o los registros de otros usuarios solo llegan a la página si el
punto de llamada los pasa explícitamente en `props`, donde un revisor los ve
y `fox inspect` los lista. Las props son públicas, como el HTML que las
rodea: nunca pases secretos, tokens ni identificadores de sesión.

## 5. Hidratación y actualizaciones del DOM

Cuando llega su disparador, el cargador:

1. carga el runtime y el archivo de planes, una vez por página;
2. lee el bloque, comprueba `format`, comprueba que `plan` coincide con el plan
   cargado y valida `inputs` contra el schema de las props;
3. calcula el estado inicial y genera la isla como cadena HTML en WASM, con
   los mismos atributos raíz del motor que el servidor;
4. analiza esa cadena dentro de un `<template>` y aplica la **comparación
   estructural** de abajo contra la raíz viva;
5. **lee los valores vivos de los controles**: para cada control con
   `fox:bind`, en orden de documento, lee la propiedad viva `value`,
   `checked` o la opción seleccionada y la aplica al estado como lo haría ese
   enlace. Con `load="interaction"` (o una carga lenta), el texto escrito
   antes de la hidratación pasa a ser estado y nunca se pierde ni se
   reinicia. Un valor que no encaja en el campo sigue las reglas del enlace
   (un campo numérico recibe `null`);
6. si el paso 5 cambió el estado, vuelve a generar y aplica el morph a la
   raíz, que deja en su sitio los valores escritos porque las propiedades
   solo se asignan cuando difieren;
7. añade un listener delegado por cada tipo de evento que use la isla y pone
   `data-fox-state="ready"` en la raíz.

Durante estos pasos no se ejecuta ninguna acción `fox:on-*`: solo los enlaces
leen valores vivos, y los demás eventos anteriores a la hidratación no se
repiten.

**Comparación estructural.** El cargador recorre en orden el render y la raíz
viva y exige los mismos nombres de elemento, el mismo texto y comentarios y,
en cada elemento, todos los atributos que emite el render con el mismo valor.
Los atributos que el render no emite se ignoran, así que atributos de
extensiones como los `data-gramm*` de Grammarly no bloquean la hidratación.
Una lista fija de atributos que el usuario puede cambiar es estado vivo, no
una discrepancia: `open` en `details` y `dialog`. Los valores de formulario
se comparan como sus atributos HTML, que escribir no cambia; el estado vivo
del formulario es tarea del paso 5. Un nodo de más o de menos es una
discrepancia.

**Discrepancia.** Si cualquier comprobación falla, el HTML del servidor queda
intacto e inerte. La raíz recibe `data-fox-state="mismatch"` (o `"failed"`
cuando el runtime no pudo cargar) y la consola recibe un único error con un
código estable, el módulo, la instancia y la ruta del primer nodo distinto.
El runtime nunca genera encima de un DOM distinto, así que no hay deriva
silenciosa. Las causas típicas son una página vieja en caché tras un
despliegue (la detecta `plan`) y extensiones que insertan nodos en la isla
(las detecta la comparación).

**Actualizaciones.** Ante un evento, el cargador busca el `data-fox-h` más
cercano dentro de la raíz y pasa al runtime la instancia, el número de
handler, el tipo de evento y, para un control enlazado, su valor (cadena o
booleano). El runtime aplica la acción y devuelve el HTML nuevo de la isla.
El cargador guarda el render anterior y aplica al DOM vivo un **morph
posicional** de la diferencia entre ambos renders: si coinciden el tipo de
nodo y la etiqueta, corrige los atributos que cambiaron entre renders y sigue
con los hijos; si no, sustituye el nodo. El texto cambia en su sitio, y las
propiedades `value`/`checked` de los formularios solo se asignan cuando
difieren. Nunca se tocan los atributos que el render no emitió (los ajenos),
la lista de atributos del usuario salvo que el propio render los cambie, los
atributos raíz del motor `data-fox-island` y `data-fox-load`, ni el
`data-fox-state` del cargador.

Por qué esta estrategia:

- Sustituir el subárbol es el código más pequeño, pero `fox:bind` vuelve a
  generar la isla con cada tecla. Sustituir haría perder el foco, el cursor y
  la composición IME cada vez, así que la primera isla útil no funcionaría.
- Un DOM virtual con claves en WASM necesitaría bindings del DOM (`web-sys`),
  una llamada FFI por nodo y más código en el binario cuyo tamaño importa.
- El morph va en el cargador fijo, con una estimación de menos de 1,5 KB
  gzip, y WASM sigue siendo una función pura de (plan, props, estado, evento)
  a HTML, la misma función que en el servidor. El emparejamiento posicional
  puede mover estado transitorio del DOM (un `details` abierto) cuando cambia
  una lista. Una etapa posterior añade `key` a `fox:each` para emparejar por
  clave.

## 6. Entrega del runtime

Tres archivos bajo una **ruta base explícita** que elige el host (Fox no añade
prefijos implícitos). Cada nombre lleva `<hash>`, los primeros 16 dígitos
hexadecimales del SHA-256 de los bytes de ese archivo, así que un nombre nunca
apunta a otro contenido:

| Archivo | Contenido | Cambia |
| --- | --- | --- |
| `islands.<hash>.js` | El cargador revisado más el código de enlace de `wasm-bindgen`, generado con la versión fijada en `Cargo.lock` | Con cada versión de Fox |
| `islands.<hash>.wasm` | Evaluador, renderizador, validador de planes e intérprete de acciones; sin compilador ni parser HTML | Con cada versión de Fox |
| `islands-plans.<hash>.json` | `fox-island-plan-1`: los planes precompilados de todos los módulos isla del sitio o la app, y los fragmentos que usan | Con cada compilación |

El cargador y el runtime se compilan en la CI de release y se incrustan en el
binario `fox`; no se guardan en el repositorio. `fox site build` y una `App`
los copian desde el binario, así que ninguno necesita herramientas WASM. Cada
archivo publicado recibe además copias precomprimidas `.br` y `.gz` generadas
al compilar, y Fox sirve la que permita el `Accept-Encoding` de la petición,
con `Content-Encoding` y `Vary: Accept-Encoding`. La cabecera recomendada para
los tres archivos es `Cache-Control: public, max-age=31536000, immutable`; una
`App` la envía.

`<fox:islands>` emite las URL exactas, así que nada se deduce ni se adivina:

```html
<script type="module" src="/fox/islands.4be1c09d2f7a6e53.js" data-fox-wasm="/fox/islands.91c3e7a0b5d2f468.wasm" data-fox-plans="/fox/islands-plans.0d8f6a2c4e1b7395.json"></script>
```

El cargador lee las dos URL solo de su propio elemento `<script>`: el script
`type="module"` cuyo `src` resuelto es igual al `import.meta.url` del
cargador. (`document.currentScript` es `null` en los scripts de módulo.)
Nunca busca `data-fox-plans` en todo el documento, así que un atributo
falsificado en otro sitio se ignora. El runtime exporta su versión de Fox; si no es la
del cargador, la hidratación se detiene con `island_runtime_version_mismatch`.
Una página en caché de una compilación anterior sigue nombrando los archivos
de esa compilación, así que el host debería mantenerlos disponibles mientras
se puedan servir esas páginas; si no, la carga falla con
`island_runtime_failed` y la página se queda en HTML del servidor.
`fox site build` y `preview` publican los archivos como assets declarados a
partir de un nuevo bloque `islands` en `fox.site.json`, y una `App` los sirve
con el manifiesto estático explícito que ya existe. Ambos deben servir `.wasm`
como `application/wasm`; la tabla MIME de los sitios no lo tiene hoy.

**Los planes se precompilan.** Compilar en el navegador obligaría a enviar el
compilador y `html5ever`: solo el tokenizador midió unos 100 KB en brotli.
Además, cada carga de página volvería a compilar, y el cliente no podría
demostrar que usa el mismo plan que el servidor. Precompilar cuesta un formato
de plan versionado con JSON Schema y un validador acotado en el runtime (como
mucho 512 KiB por archivo de planes). Es el mismo intercambio que la
separación actual entre compilar una vez y generar muchas.

**Carga diferida.** `load` es obligatorio y tiene tres valores:

- `visible`: un `IntersectionObserver` ve la raíz;
- `idle`: `requestIdleCallback`, o un temporizador de 2 segundos donde no
  existe;
- `interaction`: el primer `pointerover`, `focusin` o `touchstart` sobre la
  raíz.

No se carga nada antes del primer disparador. En v1, un evento que ocurre
antes de que termine la hidratación no se repite: se comporta como sin
JavaScript. Los valores escritos en controles enlazados son la excepción: la
hidratación los lee (sección 5).

**Presupuesto de tamaño.** Todavía no hay una cifra fija. La etapa I3 empieza
midiendo una compilación real solo del runtime (sin compilador, sin
`html5ever`, sin `url`); el presupuesto se fija a partir de esa medición y se
aplica como comprobación de CI sobre el `.wasm` y el cargador, sin comprimir
y comprimidos. *Estimación, no medición:* unos **160 KB gzip** para
el `.wasm` del runtime. Es la demo medida con perfil de tamaño (359 KB gzip) menos el
tokenizador de `html5ever` (123 KB) y `url` (78 KB) por separado; esas
compilaciones aisladas son cotas superiores, así que la estimación es
aproximada (mediciones abajo).

## 7. Seguridad

**CSP.** La política recomendada para páginas con islas es:

```text
default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; media-src 'self'; object-src 'none'; base-uri 'none'; require-trusted-types-for 'script'; trusted-types fox
```

No hay `unsafe-inline` ni `unsafe-eval`. `wasm-unsafe-eval` **es necesario**.
Medido en Chromium 159: solo con `script-src 'self'`, `WebAssembly.compile` y
`compileStreaming` fallan con `CompileError` y una violación de `script-src`
por `wasm-eval`. Al añadir `'wasm-unsafe-eval'` ambos funcionan. El código de
enlace generado no contiene `eval` ni `new Function`. Fox no envía hoy ninguna
cabecera CSP.

Cada directiva es explícita, porque el motor acepta marcado estático del autor
que esta política bloquea. `style-src 'self'` bloquea los atributos `style`
estáticos en línea: lleva esas reglas a una hoja de estilos. `img-src`,
`style-src`, `font-src`, `media-src` y `connect-src` solo permiten el origen
de la propia página: para un asset de otro origen, como un CDN de imágenes,
añade ese origen a la directiva correspondiente.

La etapa I4 añade un **helper opcional de cabecera CSP**. Recibe listas
explícitas de orígenes permitidos por directiva (`img`, `style`, `font`,
`media`, `connect`), parte de la política de arriba y rechaza comodines y
palabras clave `unsafe-*` (`invalid content security policy`). La aplicación
lo activa en su código. Un sitio lo activa en el bloque `islands` de
`fox.site.json`, con las mismas listas, y `fox site preview` solo envía la
cabecera cuando el sitio lo activa. En los sitios que lo activan, `fox check`
avisa de atributos `style` estáticos y de URL a orígenes que faltan en las
listas. Las listas de una app viven en su código, que `fox check` no compila,
así que para las apps `fox inspect` informa la política del helper en el
campo `islands`.

**Sin `innerHTML` no confiable.** La única cadena HTML que analiza el cargador
es la salida del runtime: el render escapado del motor a partir de un plan
comprobado. Entra en un `<template>` a través de una política Trusted Types
llamada `fox`, donde el navegador la admite. Medido: con
`require-trusted-types-for 'script'`, asignar una cadena directamente lanza
`TypeError`, mientras que la política funciona.

**Los mismos rechazos.** Las islas usan el mismo compilador y el mismo
codificador. El escapado de texto y atributos y la lista de atributos
dinámicos permitidos se aplican en WASM exactamente igual que en el servidor,
más las reglas de islas de las secciones 1 y 2.

**Modelo de amenazas del estado en el cliente.** El usuario controla su
navegador y puede editar el bloque de datos, la memoria WASM o las llamadas a
ella. Por eso el estado de una isla es entrada del usuario, nunca autoridad:

- En las etapas I1–I5 las islas no envían nada a ningún sitio, así que
  manipularlas solo cambia la vista de quien lo hace.
- El runtime valida las props al hidratar y cada cambio de estado contra los
  tipos y límites declarados. Esto detecta páginas viejas o corruptas; no
  convierte al cliente en confiable.
- Los valores inyectados siguen pasando por el codificador, así que un fallo
  del servidor que meta texto de usuario en las props no puede convertirse en
  marcado.
- El cargador solo lee los atributos `data-fox-*` reservados del motor, que
  el marcado del autor no puede escribir en un bundle con islas. Toma las URL
  del runtime y de los planes solo de su propio elemento `<script>`,
  identificado por `import.meta.url`, y no lee ninguna propiedad global o con
  nombre del DOM, así que ni un atributo falsificado ni un `id` dinámico
  pueden desviarlo o suplantarlo (DOM clobbering).
- Cuando exista una etapa de red, el servidor deberá validar todo lo que una
  isla envíe como datos de petición no confiables (validación tipada, 422),
  con protección CSRF, como para cualquier formulario.

## 8. Sin JavaScript

La página tiene que seguir siendo correcta como HTML del servidor:

- El servidor genera cada isla en su estado inicial, y la comprobación sin
  JavaScript de `verify_website.py` se aplica sin cambios.
- `fox:on-click` exige `type="button"`, de modo que un botón no hace nada sin
  JavaScript en lugar de enviar un formulario exterior.
- Un formulario con `fox:on-submit` se sigue enviando de forma nativa sin
  JavaScript. Dale un `action` y un `method` estáticos cuando el servidor
  deba atender ese caso.
- El contenido tras `fox:if` no existe hasta que cambia el estado. Para
  mostrar y ocultar algo que deba funcionar en todas partes, mejor `details`
  nativo.
- Un cargador bloqueado, la falta de WebAssembly o un fallo de CSP dejan la
  misma página que sin JavaScript.

## 9. Herramientas

**Diagnósticos.** Tipos aceptados. Los números se asignan en el orden de la
tabla cuando entra cada código (hoy después de `FOX-T0098`, `FOX-K0023` y
`FOX-C0037`, y desde `FOX-R0001` en el área nueva), con entrada en el
catálogo y tests como siempre:

| Tipo | Área | Significado |
| --- | --- | --- |
| `invalid_island_header` | T | `Island::` mal formado, repetido o combinado con `Fragment::`/`Slot::` |
| `invalid_state_declaration` | T | Sintaxis `State::` incorrecta, `?`, o un inicializador que lee algo distinto de Inputs externos (incluido un Input calculado) |
| `state_name_conflict` | T | Un campo de estado comparte nombre con otro campo o con un Input |
| `invalid_action` | T | Sintaxis `Action::` incorrecta, operación o parámetro desconocidos |
| `unknown_action` | T | Un evento nombra una acción que la isla no declara |
| `action_target_not_state` | T | Una operación apunta a algo que no es un campo de estado de primer nivel |
| `action_operation_type` | T | `toggle` sobre algo que no es booleano, `append`/`remove` sobre algo que no es un array, tipo de valor o de índice incorrecto |
| `action_conflicting_writes` | T | Dos escrituras al mismo campo dentro de una acción (un enlace no es una escritura de la acción) |
| `action_argument_mismatch` | T | Número o tipos de argumentos incorrectos en un evento |
| `unsupported_island_event` | T | Un atributo `fox:` fuera del conjunto cerrado, o sobre un elemento que no lo admite |
| `island_button_type` | T | `fox:on-click` en un botón sin `type="button"` |
| `invalid_bind_target` | T | `fox:bind` en un elemento incorrecto, una ruta que no es estado o un campo de tipo incorrecto, o con su propio `value`/`checked` |
| `island_directive_outside_island` | T | `fox:on-*` o `fox:bind` en un módulo que no es una isla |
| `static_event_handler_in_island` | T | Un atributo `on*` estático dentro de una isla |
| `reserved_fox_attribute` | T | Un módulo isla escribe un atributo `data-fox-*`, u otro módulo de un bundle con islas escribe uno de los nombres del motor |
| `island_data_reference` | T | Un módulo isla, o un fragmento que use, lee `data` |
| `island_helper_call` | T | Una isla llama a un helper |
| `island_dynamic_url` | T | Una isla interpola `href` o `src` |
| `island_invocation` | T | `fox:component` sobre una isla, `fox:island` sobre algo que no lo es, fills, o `load` ausente o inválido |
| `nested_island` | T | Una isla alcanzable desde dentro de otra isla |
| `island_slot` | T | Un módulo isla declara un slot |
| `island_root` | T | El marcado de la isla no es exactamente un elemento |
| `island_runtime_missing` | T | Una página puede generar islas pero su documento no tiene `<fox:islands>`, o lo tiene dos veces o fuera de `body` |
| `resource_limit.island_props_bytes`, `resource_limit.island_state_bytes`, `resource_limit.islands`, `resource_limit.island_plans` | T | Se superan, al generar en el servidor, las props por bloque, el estado inicial, el límite por página o el del archivo de planes |
| `island_plan_mismatch` | R | El `plan` del bloque no es el plan cargado |
| `island_state_invalid` | R | El bloque está mal formado o sus props no cumplen su schema |
| `island_hydration_mismatch` | R | El DOM vivo difiere del render WASM en nombres, texto o atributos emitidos |
| `island_runtime_version_mismatch` | R | El cargador y el runtime son de versiones distintas de Fox |
| `island_runtime_failed` | R | El runtime o los planes no se pudieron cargar o validar |
| `island_action_failed` | R | Una acción falló; el estado no cambia |
| `invalid_islands_config` | K | El bloque `islands` de `fox.site.json` no es válido |
| `islands_without_config` | K | Hay páginas que generan islas pero el manifiesto no tiene bloque `islands` |
| `inline_handler_with_islands` | T, aviso | `fox check`: una página que genera islas también tiene un atributo `on*` estático, que la CSP bloquea |
| `javascript_url_with_islands` | T, aviso | `fox check`: una página que genera islas también tiene una URL `javascript:` estática, que la CSP bloquea |
| `inline_style_with_csp` | T, aviso | Una página con islas, en un sitio que activa el helper CSP, tiene un atributo `style` estático, que `style-src 'self'` bloquea |
| `cross_origin_url_with_csp` | T, aviso | Una página con islas, en un sitio que activa el helper CSP, tiene una URL estática a un origen que falta en la lista correspondiente |
| `invalid islands base path` | C | La ruta base de islas del host no es una ruta URL absoluta y normalizada |
| `invalid content security policy` | C | El helper CSP opcional recibió una directiva inválida o insegura |

`FOX-R` es un área nueva para los errores que el cargador y el runtime
producen en el navegador. El catálogo (`src/diagnostics/catalogue.rs`), el
bloqueo `diagnostic-codes.tsv` y la tabla de áreas de
[Diagnósticos](diagnostics.md) la incorporan cuando entren las etapas I2 e I3.
Los códigos de ejecución aparecen en la consola con el mismo código y la misma
pista, y en los tests de navegador. Las colisiones entre los archivos de islas
y páginas o assets usan el código de colisión de rutas que ya existe.

**`fox inspect`.** Para una app, un campo `islands` opcional y aditivo en
`app-description-v1`, permitido dentro de `format_version` 1. Vale `null`
cuando la app no sirve islas. Lista las URL de los archivos y, por cada módulo
isla: su id, categoría, hash de plan, schema de props (lo que se serializa),
schema de estado, acciones (nombre, parámetros, campos que escribe) y enlaces
de eventos (elemento, evento, acción). Solo contiene estructura, nunca
valores.

Un sitio estático no es una app, así que `fox inspect <path>/fox.site.json`
imprime una **descripción de sitio** aparte: `kind` `"fox.site"`,
`format_version` 1, validada con su propio
`docs/contracts/site-description-v1.schema.json`. El schema se escribe en la
etapa I4; sus campos obligatorios son `format_version`, `kind`,
`fox_version`, `pages` (cada una con `route` y `template`), `assets` (cada
uno con `route`) e `islands` (la misma forma que el campo de la app, o
`null`). Compila los módulos del sitio sin compilar ni ejecutar código Rust,
y nunca incluye los datos de las páginas.

**`fox check` y `fox mcp`.** `fox_check` informa los códigos nuevos sin
cambios, avisos incluidos. No hay un comando ni una herramienta aparte para
islas: forman parte de `fox inspect`, así que hay una sola forma. La
herramienta MCP `fox_inspect` devuelve cualquiera de las dos descripciones y
elige el schema según `kind`: `fox.app` contra `app-description-v1`,
`fox.site` contra `site-description-v1`; cualquier otro `kind` es
`invalid_description`. Así un agente sabe qué serializa una isla, qué estado
posee y qué eventos cambian qué, antes de leer su marcado.

**Plantillas de proyecto.** `fox site new` sigue sin JavaScript por defecto.
`fox site new <dir> --with-island` añade `islands/counter.fox`,
`<fox:islands>` en el layout, el bloque `islands` del manifiesto y la CSP, y
el `AGENTS.md` generado incluye las reglas de islas. `fox new` tendrá islas
cuando el renderizador HTTP las sirva (etapa I4), y los generadores de #147
podrán añadir `fox gen island` más adelante.

## 10. Pruebas

- **Tests unitarios del motor** (nativos): un test por código nuevo a través de
  la API pública (el catálogo lo exige); tipado de acciones y semántica de
  instantánea; números de instancia y de handler deterministas; escapado del
  bloque de datos (`</script>`, `<!--`, U+2028); ida y vuelta del JSON de
  planes y validación de planes mal formados.
- **Paridad** (nativa y WASM): para cada isla de prueba y cada secuencia de
  acciones, el HTML del runtime es igual al render del servidor con el mismo
  estado, como ya hace la prueba de paridad de la composición.
- **Navegador headless**: un `scripts/test_islands.mjs` sobre el helper de
  Chromium existente (`scripts/wasm_browser.mjs`), servido con la CSP de
  arriba. Comprueba la hidratación, cada evento y cada operación, que el texto
  escrito antes de hidratar se conserva como estado, que el foco
  y el cursor se mantienen al escribir en un input enlazado, cada modo de
  carga, que atributos ajenos y un `details` abierto antes de hidratar siguen
  dando `ready`, que un nodo insertado da `island_hydration_mismatch`, que se
  ignora un `data-fox-plans` falsificado en otro lugar de la página, que un bloque
  viejo da `island_plan_mismatch`, y que no hay ningún evento
  `securitypolicyviolation`. Cuando el sitio web tenga una isla,
  `verify_website.py --browser` mantiene su comparación sin JavaScript y añade
  una pasada con JavaScript que espera `data-fox-state="ready"`.
- **Tamaño**: `scripts/islands.py size` compila el runtime con un perfil de
  tamaño (`opt-level = "z"`, LTO, una unidad de generación de código,
  `panic = "abort"`) y muestra los tamaños sin comprimir, gzip y brotli.
  Cuando I3 fije el presupuesto, hace fallar la CI por encima de él.

## 11. Plan de implementación

Cada etapa es un PR, después de #147:

1. **I1: gramática, comprobaciones y salida del servidor** (solo nativo).
   `Island::`, `State::`, `Action::`, `fox:island`, `fox:on-*`, `fox:bind`,
   `fox:each index`, `<fox:islands>`; render del servidor con atributos
   `data-fox-*` y bloques de datos; `contract()` con schemas de props y de
   estado. Salida: cada código de compilación y de render tiene entrada en el
   catálogo y un test; las fixtures y salidas existentes no cambian.
2. **I2: formato de plan y runtime nativo.** Un JSON Schema
   `fox-island-plan-1` en `docs/contracts/` y un crate de runtime que hidrata y
   despacha en nativo; el área `FOX-R` entra en el catálogo y en el bloqueo
   TSV. Salida: paridad nativa para cada fixture y secuencia de acciones;
   planes mal formados rechazados con códigos `FOX-R`.
3. **I3: WASM, cargador y prueba en navegador.** Empieza midiendo una
   compilación real solo del runtime y fijando con ella el presupuesto de
   tamaño. Después, los archivos del cargador y del runtime, el morph
   posicional, los tres modos de carga, `scripts/test_islands.mjs` con la CSP
   estricta, los códigos `FOX-R` del navegador y la comprobación de tamaño en
   CI. Salida: el test de navegador pasa sin violaciones de CSP, incluido el
   texto escrito en un input enlazado de una isla `load="interaction"` antes
   de hidratarla, que debe sobrevivir como estado y en el campo, y atributos
   ajenos inyectados antes de hidratar, que deben llegar igualmente a
   `ready`; la CI aplica el presupuesto fijado.
4. **I4: entrega e inspección.** El bloque `islands` en `fox.site.json`,
   publicación y preview, `application/wasm`, archivos precomprimidos
   `.br`/`.gz`, el runtime incrustado en `fox` desde la CI de release,
   servirlo desde una `App`, el helper CSP opcional, los avisos de
   `fox check`, el campo `islands` en la descripción de la app y la
   descripción de sitio con `site-description-v1`. Salida: tests de extremo a
   extremo de build y preview del sitio; las descripciones de referencia de
   app y de sitio validan contra sus schemas.
5. **I5: plantilla, sitio web y guía.** `fox site new --with-island`, el
   `AGENTS.md` de la plantilla, una isla en el sitio web de Fox comprobada con
   `verify_website.py --browser`, y este ADR convertido en guía experimental.
   Salida: la verificación del sitio pasa con la isla, y `llms.json` lista la
   guía como experimental.

Después, cada una con su propio anexo de diseño: listas con clave y destinos
anidados; acciones condicionales con operadores de comparación (`==`/`!=`);
acciones de red hacia endpoints tipados; temporizadores; comunicación entre islas; helpers puros y URL dinámicas en
WASM.

## Mediciones

Medido el 2026-12-27 en Linux, Rust 1.100.1, `wasm-bindgen` 0.2.130,
Chromium 159. Son ejecuciones locales únicas, no pruebas de transferencia ni
de dispositivos.

| Qué | Sin comprimir | gzip -9 | brotli -q 11 |
| --- | --- | --- | --- |
| `fox-wasm-demo` (`python3 scripts/wasm.py build`, perfil release del repositorio) | 1.641.361 B | 476.908 B | 370.403 B |
| Lo mismo, `opt-level = "z"`, LTO fat, 1 unidad de código, `panic = "abort"`, sin símbolos | 1.073.502 B | 359.089 B | 292.648 B |
| Solo el tokenizador de `html5ever` 0.40, mismo perfil | 372.806 B | 122.778 B | 100.365 B |
| Solo parse y join de `url` 2.5, mismo perfil | 210.160 B | 78.037 B | 65.440 B |
| Solo ida y vuelta de un valor `serde_json`, mismo perfil | 44.695 B | 20.040 B | 17.868 B |
| Código de enlace `wasm-bindgen` de la demo | 13.331 B | 3.182 B | |

`wasm-opt` no estaba disponible, así que su efecto no está medido. Cada
compilación aislada incluye su propia copia de la biblioteca estándar, así que
las filas de componentes son cotas superiores de su parte.

## Consecuencias

- La interactividad se limita a las cuatro operaciones y al conjunto cerrado
  de eventos, así que cada comportamiento se ve en la cabecera y lo listan
  las herramientas.
- Las páginas con islas necesitan `wasm-unsafe-eval` en su CSP y un navegador
  con WebAssembly. Sin ellos se quedan en HTML del servidor.
- La hidratación tolera atributos ajenos y estado que cambia el usuario, pero
  no nodos ajenos: una extensión que inserta elementos en una isla la deja
  inerte, con un código, en lugar de aplicar el morph alrededor de contenido
  desconocido.
- Fox mantiene un único cargador pequeño escrito a mano, fijo para cada
  versión de Fox; las aplicaciones no escriben JavaScript.

## Decisiones del propietario

Las respuestas del propietario del 2026-12-27, aplicadas en las secciones de
arriba:

1. **Presupuesto de tamaño:** aún sin cifra fija; los 120 KB propuestos eran
   optimistas (se estiman unos 160 KB gzip). I3 mide una compilación solo del
   runtime, fija con ella el presupuesto y lo aplica en CI.
2. **Runtime precompilado:** incrustado en `fox`, compilado en la CI de
   release, sin guardarlo en el repositorio.
3. **Eventos antes de la hidratación:** no se repiten en v1.
4. **Área de diagnósticos:** un área nueva `FOX-R` para los errores del
   navegador y del runtime, que se añade al catálogo y al bloqueo TSV en I2 e
   I3.
5. **Inspección:** ni comando `fox islands` ni herramienta `fox_islands`; las
   islas forman parte de `fox inspect` y de `fox_inspect`.
6. **CSP:** un helper opcional de cabecera CSP, y avisos de `fox check` por
   handlers inline o URL `javascript:` en páginas con islas.
7. **Acciones condicionales:** ninguna en v1, y sin `==`/`!=`; una etapa
   posterior.
8. **Inputs numéricos:** `input type="number"` se enlaza a `number | null`.
9. **Compresión:** `.br` y `.gz` precomprimidos, generados al compilar.
10. **`fox:each index`:** disponible en todas partes, no solo en islas.
