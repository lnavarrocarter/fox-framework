# Contrato del lenguaje Fox: borrador 0.1

[Guía](index.md) | [English](../en/fox-language.md)

## Estado y aprobaciones

**Especificación propuesta, no ejecutable en `2.0.0-alpha.1`.**
La revisión se sigue en [#47](https://github.com/lnavarrocarter/fox-framework/issues/47).

Aprobado: valores y valores calculados con `Input::`; sintaxis de funciones
similar a JavaScript, no JavaScript completo; helpers Rust registrados;
compilación estática y renderizado dinámico desde el primer motor.

La gramática exacta, nombres de contexto, política de errores, compatibilidad
de interpolación y composición descritos aquí son propuestas. Aprobar la
dirección no aprueba cada detalle sintáctico. H2 debe fijar una versión revisada
y fixtures de conformidad antes de implementarla.

## Documento y bindings propuestos

Las declaraciones preceden al documento HTML. `Input::name;` exige un valor
nombrado suministrado explícitamente. Una asignación define un valor desde un
literal o expresión. `data` es el objeto explícito del render; `inputs` referencia
inputs declarados. No hay globals implícitos de entorno, solicitud, disco o navegador.

Ejemplos propuestos:

```text
Input::title;
Input::greeting = "Hello";
Input::heading = () => { return inputs.greeting + " " + data.site.name; };

<section>
    <h1>$title</h1>
    <p>$heading</p>
</section>
```

```text
Input::title = () => { return helpers.upper(data.site.title); };
<h1>$title</h1>
```

`helpers.upper` es ilustrativo: no es un helper existente. Un helper debe
registrarse, nombrarse y documentarse antes de aceptarlo. Se propone resolver
dependencias de inputs antes de renderizar y rechazar ciclos, declaraciones
duplicadas, bindings faltantes y referencias desconocidas.

## Subconjunto de funciones propuesto

Las funciones iniciales serían flechas sin argumentos con un único
`return expression;`. Las expresiones usarían literales aprobados, referencias
explícitas y helpers registrados. Se propone `+` tipado entre dos strings o
dos números, sin coerción JavaScript. Precisión y formato numérico deben
revisarse; no se hereda la semántica de JavaScript.

No forman parte del subconjunto asignaciones dentro de funciones, closures
sobre estado del host, `eval`, `Function`, imports, llamadas arbitrarias,
bucles, recursión, `async`, excepciones, tiempo, aleatoriedad ni acceso a red/disco.
Los helpers puros también deben respetar esos límites y presupuestos de
recursos. JavaScript general no es un fallback para expresiones no admitidas.

Esbozo gramatical, incompleto hasta revisión:

```text
declaration := "Input::" identifier (";" | "=" value ";")
value       := expression | "() => { return" expression "; }"
expression  := literal | reference | helper_call | expression "+" expression
reference   := ("data" | "inputs") "." identifier ("." identifier)*
helper_call := "helpers." identifier "(" [expression ("," expression)*] ")"
```

Precedencia, escapes, literales numéricos, identificadores, acceso a miembros y
ubicaciones de errores deben fijarse mediante fixtures. El esbozo no es una
afirmación de que esos detalles estén completos.

## Reglas de renderizado propuestas

`$name` sería la interpolación principal. `{{name}}` sería un alias de migración
para inputs declarados, no otro evaluador. El formato anidado `{{user.name}}`,
cómo escapar un `$` literal y la política del alias siguen pendientes de revisión.
Sintaxis desconocida no debe convertirse silenciosamente en un string vacío.

Se propone conservar `<section>` como HTML normal, no como orden para descartar
el contenido exterior. Layouts, componentes, condicionales e iteración necesitan
sintaxis revisada aparte. `<action>`, cuerpos `Exec::` y `<loading>` históricos
no se ejecutan ni migran automáticamente. Las directivas no soportadas deben
rechazarse explícitamente, nunca omitirse en silencio.

Interpolar texto y atributos admitidos entre comillas exige codificación
consciente del contexto. Las URLs requieren validar esquemas. Interpolaciones
en script/style, atributos de eventos u otros contextos no soportados deben
fallar, no usar escape HTML genérico. No se aprueba un bypass de HTML crudo
para el primer subconjunto. Ver el [modelo de seguridad](security.md).

## Semántica estática y dinámica

Con la misma fuente, datos explícitos y versiones de helpers, ambos modos
deben producir HTML equivalente. Obtener el contexto de build/solicitud ocurre
fuera del evaluador. Renderizado dinámico no implica ejecutar JavaScript de
plantilla en el servidor ni en el navegador.

Se proponen tipos similares a JSON: null, boolean, number, string, array y object.
No se propone stringify implícito de objetos/arrays. Valores null requeridos,
inputs opcionales y reglas de formato deben resolverse antes de H2.
Los fallos devuelven diagnósticos tipados, no salida parcial con apariencia de éxito;
el mapeo a errores HTTP corresponde a la integración de aplicación.

## Criterio de conformidad para H2

Revisar fixtures de declaraciones, valores/funciones, helpers, tipos, ciclos,
valores faltantes, sintaxis incorrecta, ubicaciones, escape contextual y
construcciones prohibidas. Incluir equivalencia estática/dinámica y límites
de recursos. Solo después se implementa y anuncia el subconjunto aceptado.
