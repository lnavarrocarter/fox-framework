# Política aprobada de recursos

[Guía](index.md) | [English](../en/resources.md) | [Helpers](helpers.md)

**Instantánea histórica de diseño H1.** Los pendientes de cifras/API siguientes
registran la revisión original, no la implementación H2. Defaults, contabilidad
y límites del control cooperativo están en la [guía del motor](engine.md).
La política aplica a renderizado estático y dinámico.

## Techos del motor y aislamiento por render

Construir el motor con límites finitos de fuente, datos de entrada, salida,
profundidad y trabajo. Cubren parsing/validación además de evaluación y trabajo
de helpers; la preparación no queda como fase ilimitada fuera de la política.

Cada render tiene presupuesto y consumo propios. Sus opciones pueden pedir
límites menores, nunca superar los techos del motor. Intentar aumentar un techo
es error de configuración, no un ajuste silencioso ni una petición aceptada.
El consumo de un render no debe consumir ni reponer el presupuesto de otro.
Compartir un motor inmutable no implica compartir contadores mutables de render.

La política todavía no fija defaults numéricos, unidades de tamaño/profundidad,
semántica de límites cero, sintaxis de configuración ni la relación entre
contabilidad de compilación y documentos compilados reutilizables. Reutilizarlos
no debe eludir límites de fuente, validación o ejecución. Los presupuestos por
render no acotan por sí solos el uso agregado del proceso ni renders concurrentes.

## Contabilidad del trabajo

El trabajo usa unidades documentadas, no solo número de llamadas ni tiempo
transcurrido. Recorrer una colección debe consumir trabajo según su tamaño;
una llamada no autoriza procesamiento ilimitado. Parsing, validación recursiva
de tipos, evaluación y tratamiento de entradas/salidas de helpers deben quedar
cubiertos por contabilidad acotada.

Los helpers cooperan con el mismo presupuesto del render; entrar a un helper
no crea otro presupuesto. Comprobar antes del trabajo y de asignaciones que
puedan superar límites, incluidos valores intermedios, no solo la salida final.

La tabla de costes, fronteras de contabilidad y frecuencia de checkpoints
requieren revisión y fixtures antes de implementar. No se promete medir
exactamente CPU, heap ni memoria residente. Los helpers nativos siguen siendo
código confiable de aplicación, no plugins aislados.

## Cancelación y plazos

Comprobar cancelación antes de cada llamada a un helper y en checkpoints durante
operaciones largas. Observar una cancelación detiene el render con error tipado;
no continuar llamando helpers ni generando una salida exitosa.

Un plazo temporal es protección adicional, no reemplaza la contabilidad ni
interrumpe por la fuerza código Rust síncrono. La cancelación es cooperativa:
un helper que se bloquee o ignore checkpoints no puede interrumpirse con
seguridad mediante un timeout async normal. No se promete latencia rígida de
interrupción ni tiempo real.

Handles de cancelación/plazo, propiedad del reloj, propagación y frecuencia
exacta de checkpoints siguen pendientes. Un control de ejecución del motor
no concede a plantillas/helpers acceso al tiempo ni a capacidades del host.

## Fallos y diagnósticos

Agotar un límite detiene el render con diagnóstico tipado que identifica el
recurso y la ubicación cuando exista. No exponer argumentos, secretos ni
detalles nativos. Identificadores exactos de error y precedencia entre fallos
simultáneos siguen pendientes.

No truncar HTML, sustituir por null/texto vacío ni devolver salida parcial como
éxito. `??` no recupera agotamientos ni cancelaciones. La integración debe
conservar este contrato; mapeo HTTP y publicación atómica de archivos necesitan
diseño propio. No se promete revertir efectos externos arbitrarios ni se
aprueba streaming de salida parcial.

## Conformidad y pendientes

Los [vectores compartidos](../contracts/resources-v0.1.json) especifican fuente,
límites y mocks cooperativos concretos para 13 escenarios del motor, conservando
IDs e invariantes originales. Prueban techos, independencia entre renders,
contabilidad, cancelación y fallos, no aislamiento de código nativo.
Ver [evidencia y límites actuales](engine.md#contratos-compartidos-ejecutables).

Antes de implementar H2, revisar cifras finitas, unidades, costes, contabilidad
de compilación, mecanismos de cancelación, frecuencia de checkpoints y formato
de diagnósticos. Validar cumplimiento del motor y cooperación de helpers
confiables en ambos modos; validar JSON no demuestra control ni aislamiento.
