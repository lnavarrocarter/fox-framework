# Visión y alcance

[Guía](index.md) | [English](../en/vision.md)

## Fox es para personas y modelos

Fox nació como un framework para ayudar a las personas a automatizar trabajo y
escribir código más rápido. Su dirección ahora es ayudar a **los modelos de
lenguaje a construir software más rápido y de forma más segura, con un
entendimiento compartido entre humanos y máquinas**: una persona y un modelo
deberían leer el mismo código, contratos, errores y documentación y llegar a la
misma conclusión sobre lo que hace la aplicación.

No es una lista de funciones. Es la regla con la que se decide cada pregunta de
diseño.

## La regla de diseño

> Cada API, configuración, error, contrato y página de documentación debe ser
> legible **y verificable** por una persona y por un modelo.

Legible significa explícito y local: de qué depende un fragmento de código, qué
acepta y qué puede hacer está escrito donde se usa, no se deduce de
convenciones, estado global ni del entorno. Verificable significa que una
herramienta lo puede comprobar —el compilador, un esquema, un test, un
validador—, de modo que ni la persona ni el modelo tengan que fiarse de una
suposición.

Cuando una opción hace que Fox sea más corto de escribir pero más difícil de
comprobar, Fox elige la comprobable.

## Lo que ya sigue la regla

Esto existe en la beta de Rust (ver las [notas de versión](release-notes.md)):

- **Configuración explícita y validada.** Cada adaptador recibe una
  configuración tipada con `validate()` y nunca lee el entorno por su cuenta
  ([contrato de adaptadores](adapters.md)). Un modelo que genera configuración
  recibe un error preciso en lugar de un valor por defecto silencioso.
- **Comportamiento acotado.** Tamaño y tiempo de petición, concurrencia,
  presupuestos de render, reintentos y colas tienen límites explícitos
  ([recursos](resources.md), [resiliencia](resilience.md)). El código generado
  no puede volverse ilimitado por accidente.
- **Errores tipados.** Los fallos son enums y valores tipados, no textos que
  haya que interpretar ([diagnósticos del motor](engine.md),
  [modelos](models.md)).
- **Contratos legibles por máquina.** Las plantillas `.fox` exportan contratos
  de contenido en JSON Schema ([motor](engine.md)); las APIs HTTP exportan
  OpenAPI 3.1 ([adaptadores HTTP](http-adapters.md)); la salud es un informe
  estructurado ([salud](health.md)).
- **Una frontera clara con la IA.** Los modelos nunca se ejecutan dentro del
  motor de plantillas. Los datos generados se validan contra un esquema antes
  de renderizarse ([datos con IA](ai.md)); los agentes solo ejecutan
  herramientas con argumentos validados, presupuestos y un hook de aprobación
  ([agentes](agents.md)).
- **Documentación bilingüe y comprobada.** Cada guía existe en español e
  inglés, y el CI comprueba los pares y los enlaces locales.
- **Documentación para modelos.** `llms.txt` y `llms-full.txt` se generan
  desde estas guías, con un estado para cada una, y `AGENTS.md` explica a los
  agentes de programación cómo construir y verificar Fox y los proyectos de
  `fox new` ([documentación legible por modelos](llms.md), [#143](https://github.com/lnavarrocarter/fox-framework/issues/143)).

## Lo planificado (H13: IA + humano)

Se sigue en el [hito H13](https://github.com/lnavarrocarter/fox-framework/milestone/13).
Lo marcado como **experimental** está implementado y tiene guía; el resto
todavía no está implementado:

- [#144](https://github.com/lnavarrocarter/fox-framework/issues/144):
  `fox inspect --json`, la aplicación descrita como datos (rutas, middleware,
  plugins, esquema de configuración, salud, OpenAPI).
  **Experimental**: [Inspect](inspect.md).
- [#145](https://github.com/lnavarrocarter/fox-framework/issues/145):
  diagnósticos pensados para corregir: códigos de error estables, posiciones y
  pistas, y `fox check --json`. **Experimental**: [Diagnósticos](diagnostics.md).
- [#146](https://github.com/lnavarrocarter/fox-framework/issues/146):
  `fox mcp`, un servidor MCP que da a los agentes de código inspect, check,
  planes de los generadores y búsqueda en la documentación.
  **Experimental**: [MCP](mcp.md).
- [#147](https://github.com/lnavarrocarter/fox-framework/issues/147):
  generadores seguros (`fox gen route|plugin|adapter`) cuyo resultado compila
  y llega con tests. **Experimental**: [Generadores](generators.md).
- [#148](https://github.com/lnavarrocarter/fox-framework/issues/148):
  un benchmark de tareas reales resueltas por modelos con Fox, para medir "más
  rápido y más seguro" en lugar de afirmarlo.

El sistema de plugins planificado ([#137](https://github.com/lnavarrocarter/fox-framework/issues/137))
sigue la misma regla: los plugins son explícitos, ordenados e inspeccionables.

## Decisiones técnicas aprobadas

- Router y middleware propios de Fox sobre Hyper/Tokio, sin Axum ni Actix.
- Documentos `.fox` con declaraciones `Input::` tipadas, valores calculados
  puros y helpers Rust registrados; sin evaluador JavaScript ni código host
  arbitrario dentro de las plantillas.
- La compilación estática y el render dinámico comparten un motor y un mismo
  conjunto de límites.
- Un crate por integración, detrás de un contrato común de adaptadores.
- Documentación en español e inglés; código e identificadores públicos en
  inglés.

## Límites

Fox no promete un framework de frontend, aislamiento de plugins,
compatibilidad con `.fox` históricos ni estar listo para producción. La
interactividad en el navegador está diseñada, no entregada: las
[islas](islands.md) hidratadas con el motor Fox en WASM se aceptaron para H14
([#166](https://github.com/lnavarrocarter/fox-framework/issues/166)) y todavía
no están implementadas. Hasta que lleguen, las páginas de Fox no tienen
hidratación ni estado en el cliente. La beta no está publicada en crates.io. Las afirmaciones
sobre velocidad, seguridad o productividad de los modelos necesitan antes
evidencia medida (#148); hasta entonces son objetivos, no resultados.

Ver el [roadmap](roadmap.md), el [lenguaje](fox-language.md), la
[seguridad](security.md) y el [kit de prensa](press-kit.md).
