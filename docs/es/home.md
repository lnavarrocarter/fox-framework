# Documentos web, con núcleo Rust.

<p class="eyebrow">Fox Framework / Experimental</p>

Construye sobre plantillas `.fox` tipadas, datos explícitos y un renderer
compartido. La generación de contenido con IA queda fuera del motor, donde
la aplicación puede revisarlo y validarlo.

<div class="actions">
<a class="button primary" href="getting-started.html">Comenzar desde el código</a>
<a class="button" href="examples.html">Explorar ejemplos</a>
</div>

<div class="feature-grid">
<section class="feature-card">
<h2>Tipado desde la base</h2>
<p>Registros con nombre, inputs explícitos, helpers Rust versionados y diagnósticos estructurados.</p>
</section>
<section class="feature-card">
<h2>Una primitiva de render</h2>
<p>Compila una vez y renderiza datos explícitos. El build de sitios reutiliza motor, layouts y componentes compartidos.</p>
</section>
<section class="feature-card">
<h2>Una frontera IA clara</h2>
<p>Exporta un contrato de contenido JSON Schema. Los modelos no se ejecutan dentro del motor.</p>
</section>
</div>

## Plantillas pequeñas. Capacidades explícitas.

Fragmento del ejemplo marketing ejecutable, con su esquema `Page` y helper
`text.upper` registrados en Rust:

```text
Input::title: string = () => helpers.text.upper(data.title);
Input::description: string = () => data.description;
<h1>$title</h1>
<p>$description</p>
```

Consulta el [ejemplo completo y sus comandos](examples.md), o lee
[el pipeline y los límites del motor](engine.md).
El [MVP WebAssembly](wasm.md) demuestra por separado render `.fox` real
en un Worker del navegador. La aceptación en dispositivos móviles sigue pendiente.

## Qué puedes probar hoy

La beta Rust en `main` contiene servidor HTTP/CLI de proyectos, motor
experimental de plantillas tipadas, normalización HTML5 y límites cooperativos,
además de los crates de integración de las [notas de versión](release-notes.md).
Comienza con la [guía de preparación](getting-started.md).
El motor tiene [contratos compartidos ejecutables](engine.md#contratos-compartidos-ejecutables),
no conformidad completa de lenguaje/HTML ni certificación de seguridad.

La rama compartida H3 también ofrece comandos experimentales de build/preview
de sitios y composición tipada de layouts/componentes.
**No hay un release Rust publicado**, garantía de producción
ni integración con proveedores IA.
Las plantillas generadas requieren revisión y preview aislado:
**compilar no sanitiza**.

## Aprende, inspecciona, contribuye

- [Guías y estado actual de implementación](index.md)
- [Ejemplos ejecutables y sus límites](examples.md)
- [Roadmap e hitos abiertos](roadmap.md)
- [Código y pull requests abiertos](https://github.com/lnavarrocarter/fox-framework/pulls)

Las guías bilingües y la referencia de API pública de esta website se compilan
y renderizan con Fox. Python prepara Markdown congelado e inputs de datos tipados;
el JSON estructurado de rustdoc aporta metadatos de API, no HTML público.
Leer la website no requiere JavaScript ni WebAssembly.
