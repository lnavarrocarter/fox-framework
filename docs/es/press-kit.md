# Kit de prensa

[Guía](index.md) | [English](../en/press-kit.md)

Textos y recursos para presentar Fox. Todo lo que hay aquí debe ser fiel a las
[notas de versión](release-notes.md): Fox 2.0.0-beta.1 es una **beta**, se
instala desde Git, **no está publicada en crates.io**, no tiene garantía de
producción y todavía no hay mediciones de rendimiento ni de productividad.

**Estado:** propuesta pendiente de aprobación del propietario (logo, textos,
descripción y temas del repositorio).

## Lema

> Fox: un framework Rust que personas y modelos entienden igual.

Alternativas:

- Construye más rápido con modelos. Verifícalo todo.
- Explícito, acotado y comprobable, para personas y LLMs.

## Frase

Fox es un framework web en Rust diseñado para que los modelos de lenguaje
construyan aplicaciones más rápido y de forma más segura, con código,
contratos y errores que personas y máquinas leen igual.

## Descripción corta (~50 palabras)

Fox es un framework web en Rust pensado para personas y modelos de lenguaje.
Configuración tipada y validada, límites explícitos, errores tipados y
contratos legibles por máquina (JSON Schema, OpenAPI 3.1) permiten que un
modelo genere código Fox y que una persona —o una herramienta— lo verifique.
La versión 2.0.0-beta.1 está disponible desde Git.

## Descripción larga (~150 palabras)

Fox nació como un framework para ayudar a las personas a automatizar trabajo y
escribir código más rápido. Su nueva dirección es ayudar a los modelos de
lenguaje a construir software más rápido y de forma más segura, con un
entendimiento compartido entre humanos y máquinas.

La regla detrás de cada decisión de diseño: cada API, error, contrato y página
de documentación debe ser legible y verificable por una persona y por un
modelo. En la práctica significa configuración tipada con `validate()` y sin
lecturas ocultas del entorno, límites explícitos de tiempo, tamaño y
concurrencia, errores tipados, contratos JSON Schema para las plantillas
`.fox` y OpenAPI 3.1 para las APIs HTTP. Los modelos nunca se ejecutan dentro
del motor de plantillas; los datos generados se validan antes de renderizarse.

La 2.0.0-beta.1 incluye un router propio sobre Hyper/Tokio, un motor de
plantillas tipado, salud, resiliencia y telemetría, y crates separados para
SQL, Redis, almacenes de documentos, proveedores de modelos, agentes,
almacenes vectoriales, eventos y despliegue. Lo siguiente: documentación
legible por modelos, `fox inspect`, un servidor MCP y un benchmark que mida el
resultado.

## Mensajes clave

1. **Una regla:** legible y verificable por una persona y por un modelo.
2. **Lo explícito gana a lo ingenioso:** configuración, límites y dependencias
   se escriben donde se usan, y se comprueban.
3. **Contratos, no suposiciones:** JSON Schema, OpenAPI 3.1, errores tipados e
   informes de salud estructurados.
4. **Una frontera clara con la IA:** los modelos producen datos; Fox los valida
   antes de renderizar, y los agentes actúan solo con presupuestos y
   aprobación.
5. **Estado honesto:** beta, código abierto, solo afirmaciones medidas.

## Anuncio de la beta

### GitHub (release / discusión)

**Fox 2.0.0-beta.1: un framework Rust para personas y modelos**

Fox 2.0 es una reescritura en Rust con un objetivo nuevo: ayudar a los modelos
de lenguaje a construir software más rápido y de forma más segura, con código
que personas y máquinas entienden igual. La beta trae un router propio sobre
Hyper/Tokio, un motor de plantillas `.fox` tipado, salud/resiliencia/
telemetría y crates para PostgreSQL/MySQL, Redis, MongoDB/DynamoDB,
Anthropic/Ollama/GitHub Models, agentes, almacenes vectoriales, eventos,
salas de sockets, Docker, Helm, systemd y AWS Lambda.

Es una beta: se instala desde Git, no desde crates.io, y no tiene garantía de
producción.
Notas de versión: https://lnavarrocarter.github.io/fox-framework/es/release-notes.html
Los comentarios son bienvenidos en las issues.

### LinkedIn

Acabamos de publicar la beta de **Fox 2.0**, un framework web en Rust
reconstruido en torno a una idea: el código debe ser tan fácil de generar para
un modelo de lenguaje como de verificar para una persona o una herramienta.

Cada API, error y contrato de Fox es explícito y comprobable: configuración
tipada con validación, límites explícitos, errores tipados, contratos JSON
Schema y OpenAPI. Los modelos nunca se ejecutan dentro del motor de
plantillas; los datos generados se validan antes de renderizar.

La beta incluye el núcleo más integraciones para SQL, Redis, almacenes de
documentos, proveedores de modelos, agentes, vectores, eventos y despliegue.
Lo próximo: documentación legible por modelos, `fox inspect`, un servidor MCP
para agentes de código y un benchmark para medir si de verdad hace a los
modelos más rápidos y seguros.

Beta, código abierto, instalación desde Git:
https://github.com/lnavarrocarter/fox-framework

### X (post)

Sale Fox 2.0.0-beta.1: un framework web en Rust para que los LLMs escriban
código que personas y herramientas puedan verificar. Configuración explícita,
comportamiento acotado, errores tipados, contratos JSON Schema + OpenAPI.
Beta, desde Git.
https://github.com/lnavarrocarter/fox-framework

## Descripción y temas del repositorio (propuesta)

- **Descripción (en inglés, como el código):** Rust web framework for people
  and LLMs: explicit, bounded and verifiable code, contracts and errors.
- **Temas:** `rust`, `web-framework`, `llm`, `ai-agents`, `code-generation`,
  `templates`, `openapi`, `json-schema`, `hyper`, `tokio`, `mcp`.

## Logo y marca

La marca es una cabeza de zorro geométrica sobre una baldosa naranja; el
logotipo añade "Fox Framework". Colores: verde oscuro `#1b2b23`, naranja
`#f1ad79`, crema `#fdf3e7` y verde secundario `#4c6a5a`.

| Recurso | Archivo |
|---|---|
| Marca (SVG) | [`website/assets/fox-mark.svg`](../../website/assets/fox-mark.svg) |
| Logotipo (SVG) | [`website/assets/fox-logo.svg`](../../website/assets/fox-logo.svg) |
| Favicon (SVG) | [`website/assets/favicon.svg`](../../website/assets/favicon.svg) |
| Favicon 32 px (PNG) | [`website/assets/favicon-32.png`](../../website/assets/favicon-32.png) |

Deja alrededor de la marca un margen igual a un cuarto de su ancho, no cambies
el color del zorro ni deformes la baldosa, y usa el logotipo sobre fondos
claros.
