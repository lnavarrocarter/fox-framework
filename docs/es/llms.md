# Documentación legible por modelos: llms.txt y AGENTS.md

[Guía](index.md) | [English](../en/llms.md)

**Estado:** disponible. Seguimiento en
[#143](https://github.com/lnavarrocarter/fox-framework/issues/143).

Fox publica sus guías en dos archivos de texto plano para modelos de lenguaje,
y mantiene un `AGENTS.md` para agentes de programación en el repositorio y en
cada proyecto que crea `fox new`. Son la forma en que un modelo aprende Fox,
así que se generan desde las mismas guías que leen las personas y se
comprueban en CI.

## Los archivos

| Archivo | Dónde | Para |
| --- | --- | --- |
| `llms.txt` | <https://lnavarrocarter.github.io/fox-framework/llms.txt> | Un índice: un resumen y cada guía con una descripción de una línea y un estado |
| `llms-full.txt` | <https://lnavarrocarter.github.io/fox-framework/llms-full.txt> | El texto completo de las mismas guías, en el mismo orden, salvo las que solo se enlazan |
| `AGENTS.md` | [raíz del repositorio](../../AGENTS.md) | Agentes que modifican Fox: entorno, comandos de verificación, convenciones, reglas de seguridad |
| `AGENTS.md` | raíz de un proyecto de `fox new` | Agentes que construyen una aplicación con Fox |

Ambos archivos de texto siguen la [convención llms.txt](https://llmstxt.org/):
un H1, un resumen en cita, notas y secciones de enlaces. La última sección,
**Optional**, reúne decisiones de diseño y contexto que un agente puede omitir
si tiene poco contexto. Cada página del sitio enlaza a los dos archivos en su
pie.

## Estados

Cada guía lleva un estado, para que un modelo no confunda un plan con una
funcionalidad:

- **available:** implementado en la beta y probado en CI.
- **experimental:** implementado, pero la API o el lenguaje pueden cambiar.
- **design:** una dirección aprobada o aceptada, no una afirmación de
  implementación.
- **planned:** no implementado.
- **reference:** contexto, política o historia.

En `llms-full.txt` cada guía empieza con su URL de origen, su sección y su
estado. Los estados y las descripciones están en inglés, como las guías que
incluyen.

## Cómo indicárselos a un agente

- **Chat o modelo con navegación:** dale la URL de `llms.txt` y pídele que lea
  las guías que necesite, o pega `llms-full.txt` en el contexto.
- **Agente de programación en un proyecto Fox:** muchos agentes de
  programación leen `AGENTS.md` por sí solos; para uno que lee otro archivo,
  como el `CLAUDE.md` de Claude Code, haz que ese archivo apunte a
  `AGENTS.md`. El archivo generado enlaza a ambos archivos de texto.
  Consérvalo y añade las reglas de tu proyecto.
- **Agente de programación que trabaja en Fox:** lee el `AGENTS.md` del
  repositorio, que lista los comandos exactos que deben pasar antes de dar un
  cambio por terminado.

## Cómo se generan

`python3 scripts/docs.py build` genera ambos archivos desde las guías en inglés
de `docs/en/`; nada se copia a mano. El catálogo revisado
[`website/llms.json`](../../website/llms.json) fija el orden, las secciones, las
descripciones y los estados. Cada guía en inglés debe aparecer en él o quedar
excluida con un motivo, así que el build falla si una guía nueva no se ha
clasificado. Una guía listada con `"full": false` aparece en `llms.txt` como
enlace marcado "not in llms-full.txt", pero su texto no entra en
`llms-full.txt`. La marca significa "un diseño que esta versión de fox no
implementa", así que solo se permite en una guía `design`, como el
[ADR de islas](islands.md): un agente no lo necesita para escribir código
Fox hoy, y `fox mcp` da a cada resultado y lectura suya el aviso "Design, not
implemented in this fox version" (las demás guías de diseño reciben un aviso
más suave; ver [el servidor MCP](mcp.md#estado-de-las-guías)). Las páginas internas quedan fuera: el kit de prensa, la política
de preparación de releases, los procedimientos de aceptación móvil y las
revisiones históricas. La portada y el índice de guías también, porque
`llms.txt` los sustituye.

Los enlaces pasan a ser URLs absolutas del sitio publicado. Los enlaces al
repositorio apuntan al commit compilado, y las mismas entradas dan siempre los
mismos bytes.

`python3 scripts/verify_website.py` comprueba que:

- ambos archivos se publican en la raíz del sitio y todas las páginas los
  enlazan;
- cada enlace de `llms.txt`, y cada enlace al sitio de `llms-full.txt`, llega
  a una página publicada (y a su ancla);
- `llms.txt` no pasa de 16 KiB y `llms-full.txt` no supera su **presupuesto de
  400 KiB**, unos 100.000 tokens, para que quepa en un contexto de modelo. Sube
  el presupuesto en `scripts/llms.py` y aquí a la vez, de forma deliberada.

## Límites

Los archivos describen las guías, no toda la API: la
[referencia de la API](https://lnavarrocarter.github.io/fox-framework/fox_framework/index.html)
cubre el crate `fox-framework`, y cada crate adaptador se documenta en su
rustdoc. Solo se incluyen las guías en inglés; las guías en español tienen los
mismos nombres bajo `/es/`. Un modelo que lee estos archivos puede equivocarse
igualmente; lo que verifica un cambio son las pruebas y comprobaciones que
lista `AGENTS.md`.
