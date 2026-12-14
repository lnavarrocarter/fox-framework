# Contrato del lenguaje Fox: borrador 0.1

[Guía](index.md) | [English](../en/fox-language.md)

## Estado y aprobaciones

**Borrador histórico H1.** Las propuestas pendientes registran aquella revisión.
Las aprobaciones posteriores y el subconjunto H2 implementado están en la
[guía del motor](engine.md); este borrador no es referencia actual de implementación.
La revisión se sigue en [#47](https://github.com/lnavarrocarter/fox-framework/issues/47).

Aprobado: valores y valores calculados con `Input::`; sintaxis de funciones
similar a JavaScript, no JavaScript completo; helpers Rust registrados;
compilación estática y renderizado dinámico desde el primer motor.

Bindings Input, [tipos](types.md) y [expresiones/dependencias](expressions.md)
son decisiones aprobadas. Gramática completa de documento/tipos,
API/cifras concretas de recursos de helpers, contextos HTML y composición
siguen pendientes. Ni aprobación ni datos de conformidad implican un motor
existente. H2 debe fijar una versión revisada antes de implementar.

## Contrato aprobado de bindings Input

Todos los Input declaran tipo, también los calculados. Las entradas externas
distinguen valores requeridos, opcionales y tipos nullable:

```text
Input::title: string;
Input::subtitle?: string;
Input::description: string | null;
Input::greeting: string = "Hello";
Input::heading: string = () => inputs.title;
Input::label: string = () => { return inputs.subtitle ?? "Fox"; };
```

| Declaración | Sin binding externo | Con binding externo |
| --- | --- | --- |
| Requerido, sin default | Error, también para tipos nullable | Validar el tipo declarado |
| Opcional `?`, sin default | Estado interno Missing | Validar el tipo declarado |
| Default literal | Usar el default declarado | Usar el valor suministrado y válido |
| Flecha calculada | Evaluar el cálculo una vez por render | Rechazar intentos de sobrescribir el cálculo |

Los defaults literales son sobrescribibles; las flechas son cálculos no
sobrescribibles. No se aprueban todavía inicializadores de expresión sin
función. Defaults y resultados deben cumplir el tipo declarado. Un valor
externo inválido produce error; no activa el default.

Se comprueba presencia del binding, no truthiness: `false`, `0` y `""` no
activan defaults. Null tampoco activa un default literal y solo se admite con
tipo nullable explícito. `T | null` no vuelve opcional una entrada.
Solo `?` o un default literal permiten omitirla.

Resolver valores externos en este orden: valor suministrado, default literal,
Missing opcional y error por requerido faltante. Un default tiene prioridad
sobre Missing aunque la declaración tenga `?`. Los cálculos rechazan
sobrescrituras externas y producen su resultado tipado.

Missing es un estado interno derivado de omitir un opcional, no null ni un
valor especial que pueda suministrar un cliente JSON. Los operadores normales
no convierten silenciosamente Missing o null a otro tipo.

La interpolación directa admitida de Missing o null válido produce texto vacío
como regla explícita. Eso no convierte en éxito un requerido ausente, un valor
inválido o una variable desconocida. Las restricciones de contexto HTML siguen
aplicándose aunque el resultado sea vacío.

## Valores calculados y coalescencia aprobados

Las funciones no reciben argumentos y admiten ambas formas:

```text
Input::short: string = () => inputs.title;
Input::block: string = () => { return inputs.title; };
Input::label: string = () => inputs.subtitle ?? "Fox";
```

Los calculados no admiten `?`; los resultados nullable declaran `T | null`.
En un render exitoso, todos los cálculos se ejecutan una vez, también los no
usados: dependencias primero y orden de fuente entre los disponibles.
Validar bindings/defaults antes de calcular y detenerse al primer fallo.
No reutilizar inputs resueltos de otro render. Ver [evaluación](expressions.md).

`left ?? right` evalúa la derecha solo cuando la izquierda es Missing o null.
Conserva `false`, `0` y `""`. Los valores conservados de la izquierda y el
resultado derecho deben cumplir el tipo declarado; Missing/null descartados
no contribuyen al tipo del resultado. La coalescencia no oculta referencias
desconocidas ni datos externos inválidos.
`+` tiene mayor precedencia que `??`; ambos asocian a la izquierda. Se admiten
paréntesis de agrupación. Las reglas numéricas están en el [contrato de tipos](types.md).

## Integración de documento propuesta

Las declaraciones preceden al HTML. `inputs` referencia entradas declaradas;
`data` es un objeto explícito de datos de render propuesto. Su esquema completo
y reglas de miembros siguen pendientes. No hay globals implícitos de entorno,
solicitud, disco ni navegador.

Documento ilustrativo con las reglas de bindings:

```text
Input::title: string = "Fox";
Input::subtitle?: string;
Input::heading: string = () => inputs.subtitle ?? inputs.title;

<section>
    <h1>$title</h1>
    <p>$heading</p>
</section>
```

```text
Input::title: string = () => { return helpers.upper(data.site.title); };
<h1>$title</h1>
```

`helpers.upper` es ilustrativo: no es un helper existente. Un helper debe
registrarse, nombrarse y documentarse antes de aceptarlo.
Registro, firmas tipadas, namespaces, versiones y ejecución cooperativa siguen
el [contrato aprobado de helpers](helpers.md). Las dependencias aprobadas
admiten referencias posteriores, validan todas las referencias/tipos antes de
evaluar y rechazan ciclos incluso por ramas descartadas. Declaraciones duplicadas,
bindings requeridos faltantes y referencias desconocidas son errores.

## Subconjunto de funciones y gramática pendiente

El bloque contiene un único `return expression;`; la forma corta, una expresión.
Se aprueban literales escalares, referencias a inputs, helpers registrados,
`+`, `??` y paréntesis; el esquema de raíz/miembros de `data` sigue propuesto.
Se aprueba `+` entre dos strings o dos números, sin coerción y con resultado
numérico finito. Precisión binary64 y formato de escalares siguen el
[contrato de tipos](types.md); la notación exacta de exponentes queda pendiente.

No forman parte del subconjunto asignaciones dentro de funciones, closures
sobre estado del host, `eval`, `Function`, imports, llamadas arbitrarias,
bucles, recursión, `async`, excepciones, tiempo, aleatoriedad ni acceso a red/disco.
Los helpers puros también deben respetar esos límites y presupuestos de
recursos. JavaScript general no es un fallback para expresiones no admitidas.

Esbozo gramatical, incompleto hasta revisión:

```text
declaration := "Input::" identifier ["?"] ":" type ["=" initializer] ";"
initializer := literal | "() =>" expression | "() => { return" expression "; }"
expression  := coalescing
coalescing  := addition ("??" addition)*
addition    := primary ("+" primary)*
primary     := literal | reference | helper_call | "(" expression ")"
reference   := ("data" | "inputs") "." identifier ("." identifier)*
helper_call := "helpers." identifier ("." identifier)* "(" [expression ("," expression)*] ")"
```

El esbozo además debe rechazar `?` con inicializador calculado. Los
identificadores son ASCII y distinguen mayúsculas; escalares con strings/escapes
JSON, números JSON finitos y `true`/`false`/`null`, sin comentarios, strings de
expresión entre comillas simples ni backticks. Ver [reglas y casos](expressions.md).
La producción de `data`/miembros anidados sigue propuesta, no aprobada por las
expresiones. Nombres reservados, fronteras documento/whitespace, casos extremos
de escapes Unicode, literales de colección, gramática completa de tipos y
ubicaciones de error requieren fixtures. No es una especificación completa del parser.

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

Se aprueban `string`, `boolean`, `number` binary64 finito, `T[]`, `map<T>` y
`T | null`; sin object abierto, registros fijos ni uniones generales.
Acceso a colecciones y notación exacta del formatter siguen pendientes.
Interpolar arrays/mapas directamente es error; ver [tipos](types.md).
La regla aprobada Missing/null a vacío solo es de
interpolación directa; el tipado de expresiones y la codificación por contexto
HTML siguen siendo aspectos distintos.
Los fallos devuelven diagnósticos tipados, no salida parcial con apariencia de éxito;
el mapeo a errores HTTP corresponde a la integración de aplicación.

## Datos de conformidad Input

Los [casos Input compartidos](../contracts/inputs-v0.1.json) fijan bindings
requeridos/default/opcionales/nullable, ambas flechas, sobrescrituras y `??`.
El harness experimental H2 ejecuta estos 22 casos contra el motor real;
ver [evidencia y alcance](engine.md#contratos-compartidos-ejecutables).
Las categorías de errores expresan intención, no identificadores Rust finales.
Codificación HTML, helpers, números/colecciones y gramática completa quedan
fuera de esta primera colección. Validar JSON no demuestra conformidad del motor.

## Criterio de conformidad para H2

Revisar fixtures de declaraciones, valores/funciones, helpers, tipos, ciclos,
valores faltantes, sintaxis incorrecta, ubicaciones, escape contextual y
construcciones prohibidas. Incluir equivalencia estática/dinámica y límites
de recursos. Solo después se implementa y anuncia el subconjunto aceptado.
