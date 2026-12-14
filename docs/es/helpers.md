# Contrato aprobado de helpers Rust

[Guía](index.md) | [English](../en/helpers.md) | [Tipos](types.md)

**Instantánea histórica de diseño H1.** Los pendientes de API/recursos siguientes
registran la revisión original. La [guía del motor](engine.md) describe registro
y API concretos de H2. Los ejemplos no son helpers incorporados.

## Registro e identidad

La aplicación registra explícitamente los helpers al construir el motor.
El registro es inmutable durante compilación y renders. No hay descubrimiento,
reemplazo, registro tardío ni despacho por sobrecargas. Cambiar registros
requiere construir otro motor.

Cada registro declara nombre, versión de implementación y firma tipada.
Cambiar comportamiento, incluida configuración que lo afecte, exige una versión
nueva y otro motor. Un nombre no puede registrarse dos veces, tampoco con
versiones distintas. La versión identifica comportamiento; no es argumento de
llamada. La aplicación debe suministrar metadatos correctos: una etiqueta de
versión no demuestra automáticamente identidad del código ni pureza.

Se admiten nombres simples y con namespace:

```text
helpers.upper(inputs.title)
helpers.text.upper(inputs.title)
```

Resuelven exactamente los nombres registrados `upper` y `text.upper`.
Los namespaces son segmentos de nombre, no objetos del host ni acceso a
propiedades JavaScript. No se aprueba construir nombres dinámicamente ni
buscarlos mediante datos de render. La gramática léxica completa queda pendiente.

## Firmas y valores

Los helpers reciben argumentos posicionales y declaran retorno usando la
[paleta aprobada](types.md). Sin sobrecargas, variádicos, conversión implícita
ni argumentos omitidos. Se permite un helper sin argumentos.
Validar aridad, argumentos y resultado, también colecciones anidadas y números
finitos. Nombres desconocidos y firmas incompatibles son errores, no llamadas
a implementaciones de fallback.

Firma ilustrativa, no sintaxis de registro:

```text
text.echo @ version 1: (string) -> string
text.optional @ version 1: () -> string | null
```

Missing no es tipo de argumento ni retorno. Un argumento nullable no admite
Missing implícitamente; resolverlo explícitamente, por ejemplo con `?? null`.
Una ausencia válida solo puede devolverse como null si el retorno es nullable.
El resultado sigue las reglas de interpolación: un helper string no elude la
codificación HTML ni produce HTML crudo privilegiado.

## Ejecución y pureza

Helpers síncronos, puros, acotados y escritos como código Rust confiable.
Los mismos argumentos y versión deben producir el mismo valor o fallo tipado.
Sin I/O, tiempo, aleatoriedad, globals mutables, trabajo async ni estado oculto
por solicitud. No mutar argumentos, registro ni contexto; construir resultados
nuevos dentro del presupuesto. Preparar datos externos fuera de la evaluación.
La API concreta de ownership/borrowing sigue pendiente.

Registrar **no es aislar**. Código Rust nativo puede incumplir el contrato;
el motor no demuestra que nunca use I/O ni se bloquee. No registrar plugins
no confiables con este modelo. Aislamiento de terceros requiere otro diseño.

## Límites cooperativos

Cada helper debe cooperar con un presupuesto de ejecución por render, respetar
límites de entradas/salidas y devolver error al agotarlo. Comprobar antes del
trabajo y de asignaciones que puedan excederlo, no solo al validar el resultado
final. El motor también valida valores en la frontera de llamada.

La [política aprobada de recursos](resources.md) fija techos del motor,
presupuestos independientes por render, trabajo según tamaño y comprobaciones
cooperativas de cancelación antes de llamadas y durante operaciones largas.
Cifras, unidades, costes/frecuencia exactos y API Rust concreta siguen
pendientes. Un timeout normal no puede
interrumpir con seguridad una función nativa síncrona que se bloquee o ignore
el presupuesto. No se promete preemption forzada, aislamiento de memoria ni
garantía rígida de tiempo real.

## Errores y evaluación

Un fallo de helper detiene el render con diagnóstico tipado y ubicación de
llamada. Nunca se convierte en null, texto vacío ni éxito de fallback.
`??` trata valores Missing/null, no fallos. Una llamada en la rama descartada
por cortocircuito no se ejecuta, aunque nombre y firma deben ser válidos.

La integración HTTP debe sanitizar errores al cliente; rutas, argumentos y
detalles nativos no son automáticamente seguros para exponer. Tipos exactos
de error y formato de diagnósticos siguen pendientes.

El [contrato de expresiones](expressions.md) fija el orden de cálculos y
argumentos de izquierda a derecha, conservando el cortocircuito de `??`.
No se aprueban memoización, fingerprints ni caché entre motores. Nunca reutilizar
inputs resueltos o estado específico de otro render.

## Conformidad y trabajo pendiente

Los [casos compartidos](../contracts/helpers-v0.1.json) describen identidad,
firmas, argumentos/resultados, null, fallos, cortocircuito y presupuestos agotados.
El harness H2 ejecuta 19 casos del motor; el registro inmutable se prueba con un
doctest compile-fail separado. Los metadatos seleccionan closures Rust de test,
no helpers distribuidos ni un formato externo de entrada.
Ver [evidencia y límites actuales](engine.md#contratos-compartidos-ejecutables).

Pendientes: cifras/contabilidad exacta de recursos, ABI/contexto Rust concreto,
formato de versión,
gramática de nombres, diagnósticos y conjunto/semántica de helpers incorporados.
El contrato se aplica tanto a compilación estática como a renderizado dinámico.
