# Un framework Rust que personas y modelos entienden igual.

<p class="eyebrow">Fox Framework / Beta</p>

Fox ayuda a los modelos de lenguaje, y a las personas que trabajan con ellos,
a construir aplicaciones web más rápido y de forma más segura. Configuración,
límites, errores y contratos son explícitos y comprobables: un modelo puede
generar código Fox y una persona —o una herramienta— puede verificar lo que
hace.

<div class="actions">
<a class="button primary" href="getting-started.html">Comenzar desde el código</a>
<a class="button" href="vision.html">Leer la visión</a>
<a class="button" href="release-notes.html">Notas de la beta</a>
</div>

<div class="feature-grid">
<section class="feature-card">
<h2>Explícito por defecto</h2>
<p>Configuración tipada con validate(), sin lecturas ocultas del entorno y con errores tipados. De qué depende el código está escrito donde se usa.</p>
</section>
<section class="feature-card">
<h2>Acotado y comprobable</h2>
<p>Límites de tamaño, tiempo, concurrencia, reintentos y presupuesto de render. Contratos en JSON Schema y OpenAPI 3.1 que las herramientas pueden verificar.</p>
</section>
<section class="feature-card">
<h2>Una frontera IA clara</h2>
<p>Los modelos nunca se ejecutan dentro del motor de plantillas. Los datos generados se validan antes de renderizar; los agentes usan herramientas con presupuestos y aprobación.</p>
</section>
</div>

## Una regla para cada decisión de diseño

Cada API, error, contrato y página de documentación debe ser legible **y
verificable** por una persona y por un modelo. Lee la [visión](vision.md) para
ver qué significa hoy, incluido [`llms.txt`](llms.md) para modelos, y qué está
planificado en el hito H13: `fox inspect --json`, diagnósticos que se pueden
corregir, un servidor MCP, generadores seguros y un benchmark para medir el
resultado.

## Qué trae la beta

Router y middleware propios sobre Hyper/Tokio, un motor de plantillas `.fox`
tipado, sitios estáticos y render HTTP, salud, resiliencia y telemetría, y
crates separados para SQL, Redis, MongoDB/DynamoDB, proveedores de modelos
(Anthropic, Ollama, GitHub Models), agentes, almacenes vectoriales, eventos,
salas de sockets, Docker, Helm, systemd y AWS Lambda. Ver las
[notas de versión](release-notes.md).

## Plantillas pequeñas. Capacidades explícitas.

Del ejemplo ejecutable de marketing, con su esquema `Page` y el helper
`text.upper` registrado en Rust:

```text
Input::title: string = () => helpers.text.upper(data.title);
Input::description: string = () => data.description;
<h1>$title</h1>
<p>$description</p>
```

Ver el [ejemplo completo y sus comandos](examples.md), o leer
[el pipeline del motor y sus límites](engine.md).

## Estado honesto

Es una **beta**: no está publicada en crates.io y no tiene garantía de
producción. Se instala desde Git ([primeros pasos](getting-started.md)).
Las plantillas generadas siguen necesitando revisión y vista previa aislada:
**compilar no es sanear**. Las afirmaciones sobre velocidad o seguridad para
modelos se medirán antes de hacerse.
