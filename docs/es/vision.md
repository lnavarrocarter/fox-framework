# Visión y alcance

[Guía](index.md) | [English](../en/vision.md)

## Dirección del producto

Fox debe poner los documentos `.fox` en el centro de la construcción de sitios
web en Rust, sin depender de Node.js ni de otro framework HTTP de aplicación.
El ecosistema útil de 1.x se recuperará progresivamente, sin anunciar funciones
que todavía no estén portadas.

El primer hito de sitio web utilizable es H3. La primera versión estable no
necesita todas las integraciones históricas: H7 valida el alcance acordado de H3/H4.

## Decisiones aprobadas

- Router y middleware propios sobre Hyper/Tokio, sin Axum ni Actix.
- `Input::` puede declarar un valor o un valor calculado puro mediante sintaxis
  limitada de flecha/return similar a JavaScript y helpers Rust registrados.
- Sin evaluador de JavaScript completo ni código arbitrario del host en `.fox`.
- El primer motor debe admitir compilación estática y renderizado dinámico.
- Documentación en español e inglés; código e identificadores públicos en inglés.

El [motor H2 experimental](engine.md) implementa la primera entrega vertical,
con contratos procesables para generación externa de contenido con IA.
No se afirman proveedores de modelos, publicación autónoma ni conformidad H2 completa.

## Límites

El resultado estático debe desplegarse sin un servidor Fox dinámico. El
renderizado dinámico debe usar las mismas reglas revisadas con un contexto
explícito por solicitud. JavaScript de navegador puede ser un recurso creado
por el autor; no es JavaScript ejecutado por el evaluador Rust de plantillas.

Estas decisiones no prometen hidratación, un framework frontend, aislamiento de
plugins, integraciones de datos/autenticación ni compatibilidad con `.fox`
histórico. Cada capacidad necesita su propio contrato e implementación.

## Evidencia de finalización

H1 entrega contratos bilingües revisados. H2 entrega un motor conforme.
H3 entrega un sitio generado real. H4 entrega ejemplos web/API integrados.
Pasar los tests HTTP no demuestra ninguna de esas capacidades de plantillas.
Las afirmaciones de rendimiento o seguridad necesitan mediciones o revisiones.

Ver [roadmap](roadmap.md), [lenguaje](fox-language.md) y [seguridad](security.md).
