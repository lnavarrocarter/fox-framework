# Composición en el motor compartido

[Guía](index.md) | [English](../en/composition.md)

`Engine::compile_bundle` compila un registro explícito e inmutable de fuentes
UTF-8 revisadas. El identificador es **`fox-composition-0.1`**, separado del
lenguaje de fuente única `fox-0.1`, exportado como `COMPOSITION_LANGUAGE`.
`Engine::compile` conserva su comportamiento.
El motor nativo y la demostración WASM experimental de esquema fijo comparten
compilador, evaluador, backend HTML y contabilidad de recursos.

## Módulos y cabeceras

Las claves son identificadores relativos ASCII en minúsculas. Se prohíben
segmentos vacíos, punto y padre, nombres absolutos, barras inversas y escapes.
No son rutas del sistema: el motor nunca descubre ni carga archivos.
`Use` asigna alias a identificadores literales; se resuelven al compilar,
incluso los alias sin usar. Se rechazan identificadores desconocidos, ciclos
y registros de más de 128 módulos. El límite de fuentes cuenta una sola vez
cada fuente alcanzable.

Las cabeceras preceden al marcado. Las declaraciones `Use`, `Fragment`, `Slot`
y las existentes `Input` pueden intercalarse. Esta entrada delega el documento
completo a un layout y el relleno conserva sus Inputs y locales léxicos:

```text
Use::shell = "layout.fox";
Input::title: string = () => data.title;
Use::item = "item.fox";
<fox:component name="shell" props='{"title": inputs.title}'>
  <fox:fill name="body">
    <h1>$title</h1>
    <fox:each items="data.features" as="feature">
      <fox:component name="item" props='{"text": locals.feature}'></fox:component>
    </fox:each>
  </fox:fill>
</fox:component>
```

```text
Input::title: string;
Slot::body: flow;
Slot::aside?: phrasing;
<!DOCTYPE html>
<html>
  <head><title>$title</title></head>
  <body>
    <main><fox:slot name="body"></fox:slot></main>
    <p><fox:slot name="aside"></fox:slot></p>
  </body>
</html>
```

```text
Fragment::phrasing;
Input::text: string;
<span>$text</span>
```

Este ejemplo necesita un registro raíz cerrado con `title: string` y
`features: string[]`. Los tipos de props con nombre usan los mismos registros
que los Inputs. `Type::parse` expone la gramática acotada de tipos existente;
`Engine::validate_data` mide y valida directamente la raíz registrada,
sin renderizar ni invocar helpers.
`Engine::data_schema` exporta esa misma raíz y sus definiciones como JSON Schema
independiente draft 2020-12, sin compilar una plantilla de relleno.

## Props, slots y controles léxicos

`props` debe ser una expresión objeto de la gramática Fox existente. Solo se
pueden proporcionar Inputs externos; se rechazan estáticamente claves
desconocidas/calculadas, tipos incorrectos y omisiones requeridas. Los valores
literales predeterminados, optional/Missing, null explícito y el orden de Inputs
calculados mantienen su significado. Cada invocación resuelve sus propios Inputs
una vez. No hereda los del padre implícitamente; `data` sigue siendo la raíz
explícita e inmutable compartida.

Los slots requeridos necesitan un relleno nombrado; los opcionales ausentes no
emiten nada. Un relleno explícito vacío es válido y distinto de la ausencia.
Se rechazan rellenos duplicados/desconocidos y contenido fuera de ellos.
Varios sitios de inserción del mismo slot fallan estáticamente, incluso en ramas
omitidas. Si un único sitio se ejecuta repetidamente en un bucle, la segunda
ejecución falla para esa instancia del componente. Los slots son nodos léxicos
del compilador, nunca cadenas JSON ni HTML de helpers. El relleno ve los
Inputs/locales de quien lo entrega, no los del componente receptor.

`fox:each` solo acepta arreglos ordenados; los opcionales/anulables necesitan
coalesce explícito. Vincula un alias `locals` sin sombreado y no emite nada para
un arreglo vacío. `$name` sigue designando un Input, no un local.
`fox:if` exige una expresión booleana. Las ramas falsas no invocan componentes
ni helpers, pero se comprueban todas sus referencias, tipos y ciclos.
No hay else, valores HTML crudos, recursión, importaciones dinámicas ni otra
gramática de expresiones.

Los fragmentos declaran `flow` o `phrasing`; se comprueban sus categorías y
contextos de inserción. Los elementos transparentes (a, del, ins, map, audio,
video) toman el modelo de contenido de su padre, así que `<a><div>…</div></a>`
es contenido flow y no puede insertarse en `<p>`. La composición tampoco anida
`a`/`button` dentro de `a`/`button`, ni `form` dentro de `form`, a través de
componentes, slots, fills, if o each (`nested_interactive_content`): el
navegador reestructuraría ese markup y su DOM diferiría del árbol comprobado.
Un layout documental solo puede ser el componente raíz
único de la entrada. El resultado contiene exactamente un documento HTML;
el análisis de fragmentos no emite envolturas html/head/body sintéticas.
Los controles nuevos solo admiten contenido flow/phrasing normal, nunca
atributos, comentarios, RCDATA, tablas, select, contenido ejecutable o foráneo.
La normalización HTML5 de tablas de fuente única no cambia. El texto, atributos
y URLs dinámicos mantienen el escape y la validación completa de URL existentes.
Los bundles también admiten `lang` dinámico escapado en html/a, `hreflang` en
a/link y `content` en meta con `name="description"` estático y sin
http-equiv/charset. Esto no habilita metadatos de redirección ni cambia la lista
de atributos permitidos para fuente única.

## Renderizado y errores

`CompiledBundle::render` recibe datos y bindings explícitos de la entrada.
`render_with` acepta los `RenderOptions` existentes: solo permite reducir los
límites del motor y la cancelación es cooperativa. Todos los módulos, rellenos,
iteraciones, expresiones y salida comparten **un** presupuesto/token. Las
llamadas de componentes, HTML, bucles y expresiones contribuyen a la profundidad.
Los errores no devuelven HTML parcial ni contaminan renderizados posteriores.
Los helpers nativos confiables deben cooperar; no hay aislamiento de pánicos
ni interrupción forzada.

`BundleDiagnostic` envuelve el `Diagnostic` sin cambios en `diagnostic`, con un
identificador virtual validado opcional en `module`. Los rangos de bytes UTF-8
se refieren a las fuentes originales; los errores no contienen datos enviados
ni rutas del host. `contract()` exporta el esquema de entrada, las categorías
de módulos y las interfaces de slots.

## Prueba reproducible

```sh
cargo test --locked --no-default-features --lib --test template --test composition
cargo test --locked -p fox-wasm-demo
python3 scripts/wasm.py build
GITHUB_ACTIONS=true node scripts/test_wasm.mjs
```

La prueba del navegador ejecuta los mismos casos de bundles que la nativa,
comparando HTML completo y diagnósticos de ámbitos/slots, bucles ordenados/vacíos,
tipos en ramas omitidas, ciclos sin usar, límites, cancelación y recuperación.
La demostración Worker de documento único sigue intacta. La emulación responsive
de Chromium no acredita dispositivos reales ni una API genérica estable.
