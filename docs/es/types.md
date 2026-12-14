# Contrato aprobado de tipos

[Guía](index.md) | [English](../en/types.md) | [Contrato Input](fox-language.md)

**Instantánea histórica de diseño H1.** Reglas y pendientes siguientes describen
la revisión original, anterior a aprobar registros y acceso a colecciones.
Para paleta/API implementadas en H2, ver la [guía del motor](engine.md).
Los vectores JSON ya tienen harness, no una suite exhaustiva de conformidad.

## Paleta de tipos

| Tipo | Valores aceptados |
| --- | --- |
| `string` | Strings, sin conversión implícita desde otros tipos |
| `boolean` | Exactamente true o false, no truthiness numérico/textual |
| `number` | Valores finitos de punto flotante IEEE 754 binary64 |
| `T[]` | Arrays cuyos elementos se validan contra T |
| `map<T>` | Mapas con claves string y valores validados contra T |
| `T | null` | T o un null suministrado explícitamente |

No se incluyen `int`, `float`, `any`, `object` abierto, registros de campos
fijos ni uniones generales como `string | number`. Aquí `null` es una
alternativa nullable, no un tipo declarado independiente. Missing es un estado
interno de binding opcional, no un tipo ni valor externo. `?` no agrega nullabilidad.

```text
Input::title: string;
Input::visible: boolean = true;
Input::price: number;
Input::tags: string[];
Input::labels: map<string>;
Input::notes: (string | null)[];
Input::optionalList: string[] | null;
Input::nullableValues: map<string | null>;
```

`T[] | null` hace nullable al array. `(T | null)[]` permite elementos null en
un array requerido. Arrays/mapas anidados se validan recursivamente; una
colección vacía satisface el tipo de elemento declarado. Permitir defaults
literales de colecciones sigue siendo una decisión gramatical.

Elegir estos tipos no aprueba índices, lookup de mapas, literales, orden de
claves ni helpers de colecciones. Los esquemas de campos fijos se posponen.

## Modelo numérico

`number` tiene precisión de punto flotante de 64 bits, similar al modelo
numérico JavaScript, **no a sus coerciones ni a su runtime**. Una entrada decimal
puede redondearse a binary64. No se garantiza identidad de enteros mayores
que 2^53-1. Usar strings para IDs, importes monetarios y valores exactos hasta
que exista un contrato independiente de números exactos.

Rechazar NaN, infinito positivo/negativo y operaciones que produzcan resultados
no finitos. Overflow es error, no infinito. Underflow finito y redondeo siguen
la precisión binary64; no se promete aritmética decimal exacta.

## Suma aprobada

`number + number` suma en binary64 y comprueba que el resultado sea finito.
`string + string` concatena. Cualquier otra combinación, también boolean,
null o Missing, produce error sin coerciones.
Valores externos y resultados se validan; un default o `??` no ocultan datos
inválidos.

El [contrato de expresiones](expressions.md) fija `+` por encima de `??`,
ambos asociativos a la izquierda, con paréntesis para agrupar. Los demás
operadores aritméticos quedan fuera del subconjunto aprobado.

## Interpolación directa de escalares

Strings pasan por la codificación del contexto HTML revisado, no HTML crudo.
Booleanos usan `true`/`false` en minúsculas. Números usan la representación
decimal más corta que recupera el mismo binary64, sin locale, moneda ni
separadores de miles. Cero negativo se muestra como `0`.

La elección exacta entre notación fija/exponente, normalización de exponentes
y desempates debe fijarse con fixtures antes de H2; no se promete un formatter
JavaScript concreto. Ejemplos simples acordados: `0`, `1`, `1.5`, `-2.5` y `false`.

Interpolar directamente arrays/mapas es error; transformarlos explícitamente a
un escalar soportado mediante función/helper revisado. Null y Missing opcional
producen texto vacío según el [contrato Input](fox-language.md), sin eludir
restricciones de contextos HTML no soportados.

## Revisión y conformidad

Los [casos de tipos compartidos](../contracts/types-v0.1.json) ejercitan el motor
real en 25 casos representables. Tres casos etiquetados NaN/infinito no cruzan
la API de valores JSON: se excluyen explícitamente de ejecución del motor, no
cuentan como rechazo exitoso en runtime. Las etiquetas no son entrada `.fox`.
Ver [evidencia y límites actuales](engine.md#contratos-compartidos-ejecutables).

Pendientes: gramática restante/notación numérica, acceso a colecciones,
API concreta de helpers/contabilidad de recursos y renderizado HTML contextual.
Los mismos tipos deben aplicarse en modo estático y dinámico.
