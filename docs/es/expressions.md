# Contrato aprobado de expresiones y dependencias

[Guía](index.md) | [English](../en/expressions.md) | [Inputs](fox-language.md)

Diseño aprobado, **no parser ni evaluador implementados**. La alpha Rust no
ejecuta `.fox`. Aplica al renderizado estático y dinámico. Contextos HTML,
acceso a colecciones y API concreta de recursos/helpers todavía requieren
revisión antes de implementar un motor mínimo completo.

## Operadores y agrupación

El subconjunto mínimo incluye literales, referencias a inputs, llamadas a
helpers registrados, `+`, `??` y paréntesis. No se aprueban otros operadores
ni llamadas arbitrarias. `+` tiene mayor precedencia que `??`; ambos asocian
a la izquierda. Los paréntesis cambian la agrupación.

```text
Input::label: string = () => inputs.subtitle ?? "Fox" + " Framework";
Input::grouped: string = () => (inputs.subtitle ?? "Fox") + " Framework";
Input::sum: number = () => 1 + 2 + 3;
```

La primera expresión conserva un subtítulo presente sin añadir el sufijo.
La segunda siempre añade el sufijo después de la coalescencia.

`+` admite solo number/number o string/string, sin coerción. El resultado
numérico debe ser finito. `??` evalúa su derecha solo si la izquierda es
Missing o null; no recupera errores. Los demás operandos se evalúan de
izquierda a derecha, incluidos argumentos de helpers. Agrupación y ejecución
son distintas: una rama descartada por `??` también se valida estáticamente.

## Reglas léxicas mínimas

Identificadores ASCII: comienzan por `A-Z`, `a-z` o `_`, seguidos de cero o
más letras ASCII, dígitos o guiones bajos. Los nombres distinguen mayúsculas.
Cada segmento de un helper con namespace sigue la misma regla.

Literales escalares: strings JSON entre comillas dobles con escapes JSON,
números con sintaxis JSON y palabras minúsculas `true`, `false`, `null`.
Los números se convierten a binary64 y deben ser finitos, aceptando redondeo
según el [contrato de tipos](types.md).

El signo menos de un literal negativo pertenece al número, no es un operador
unario general. Se admite `-1`; no `-inputs.amount`, `+1`, hexadecimal, `NaN`
ni `Infinity`. Números con ceros iniciales como `01` son inválidos.
Esto no fija la notación de exponentes del formatter de salida.

Sin comentarios, strings entre comillas simples ni backticks/template strings.
Estas reglas de strings de expresión no restringen atributos HTML entre
comillas normales; HTML es otro contexto del documento.

Política de nombres reservados, whitespace/fronteras exactas del documento,
casos extremos de escapes Unicode y gramática de tipos/literales de colección
requieren fixtures finales. Aprobar estos escalares no aprueba propiedades
dinámicas, lookup de mapas, índices de arrays ni esquema de la raíz `data`.

## Declaraciones calculadas

Un input calculado no admite `?`. Debe devolver su tipo declarado, nunca
Missing. Para representar ausencia, declarar retorno nullable y producir null.
Leer un opcional omitido sin resolver Missing no satisface un resultado
requerido. Los inputs externos opcionales siguen admitidos.

```text
Input::subtitle?: string;
Input::label: string = () => inputs.subtitle ?? "Fox";
Input::maybe: string | null = () => inputs.subtitle ?? null;
```

Se mantienen ambas flechas sin argumentos; el bloque contiene exactamente
un `return expression;`, no sentencias arbitrarias.

## Validación estática y dependencias

Los inputs pueden referenciar declaraciones posteriores. Validar todas las
referencias y tipos antes de evaluar, incluidas ramas que el cortocircuito
descartaría. Inputs/helpers desconocidos y tipos incompatibles fallan antes
de ejecutar helpers.

Construir dependencias con cada referencia a inputs de un cálculo, también
en ramas potencialmente descartadas. Rechazar cualquier ciclo, incluida
autorreferencia y ciclos que los valores de ejecución podrían evitar.
Es una regla estática; no ejecutar helpers para averiguar si un ciclo importa.

## Orden de evaluación por render

Validar bindings suministrados y defaults antes de ejecutar cálculos.
Rechazar sobrescrituras externas de calculados. En un render exitoso, evaluar
todos los calculados exactamente una vez, aunque no se interpolen en el HTML.

Resolver dependencias primero. Entre los cálculos disponibles para evaluar,
elegir el declarado antes en la fuente. Reconsiderar el conjunto disponible
después de cada cálculo. Así se admiten referencias posteriores sin dejar
arbitrario el orden de ejecución independiente.

Evaluar operandos de `+` y argumentos de helpers de izquierda a derecha,
conservando el cortocircuito de `??`. El primer fallo detiene el render;
los cálculos posteriores al fallo no tienen que ejecutarse. Respetar la
[política de recursos](resources.md) durante todo el proceso. No reutilizar
inputs resueltos de otro render.

## Conformidad y pendientes

Los [vectores compartidos](../contracts/expressions-v0.1.json) cubren precedencia,
asociatividad, rechazo léxico, calculados, validación estática, ciclos y orden.
Las trazas mock de helpers son metadatos de un futuro harness, no helpers
distribuidos ni API pública.

No son tests ejecutables de la alpha. Diagnósticos/ubicaciones concretas,
fronteras léxicas restantes, acceso a colecciones/datos, interpolación HTML,
cifras finitas de recursos y API de helpers deben cerrarse antes de implementar.
