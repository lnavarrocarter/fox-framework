# Modelo de seguridad

[Guía](index.md) | [English](../en/security.md)

## Estado

Este es un modelo de diseño y una lista de requisitos, **no una auditoría,
certificación ni afirmación de que el motor sea seguro**. La primera
[implementación experimental](engine.md) no es un sandbox nativo ni sanitizador
HTML. Seguimiento en
[#48](https://github.com/lnavarrocarter/fox-framework/issues/48).

HTTP ya dispone de límites de cuerpos/conexiones, plazos de lectura, handler y
escritura (clientes que no leen liberan su conexión), apagado acotado,
errores internos sanitizados y headers opcionales. Eso no aporta autenticación,
CSRF, CORS, TLS ni evaluación segura de plantillas. Los errores de parsing,
cuerpo y plazo ocurren fuera del middleware de aplicación.

## Fronteras de confianza

| Frontera | Supuesto y obligación |
| --- | --- |
| Plantillas del proyecto | Fuente controlada por un autor confiable; no se admiten plantillas arbitrarias subidas por usuarios |
| Datos del render | Potencialmente no confiables; validar y codificar por contexto |
| Helpers registrados | Código Rust confiable de la aplicación, no plugins aislados |
| Assets del navegador | Código cliente creado explícitamente, independiente de la evaluación Rust |
| Archivos y salida | Raíces del proyecto y listas de publicación autorizadas |
| Solicitudes dinámicas | Contexto aislado por render; no compartir estado/salida entre usuarios sin un diseño específico de caché |

El HTML del autor puede contener scripts; el evaluador no vuelve seguro a un
autor malicioso. Registrar un helper nativo tampoco contiene automáticamente
un helper que incumpla su contrato.

## Controles exigidos al motor

- Parsear una gramática restringida; rechazar ejecución del host y llamadas desconocidas.
- Codificar por contexto HTML. Validar esquemas URL, también después de decodificar;
  rechazar contextos script/style/eventos no admitidos en vez de escapar genéricamente.
- URLs dinámicas solo donde se revisaron: `href` en `a`/`area`, `src` en
  `img`/`source`/`audio`/`video`/`track`, y `href` en `link` con `rel` estático.
  Los links de stylesheet/icon/preload/manifest solo aceptan referencias
  relativas del mismo origen. `base`, `embed`, `object`, `script`, acciones de
  formularios y cualquier otro elemento nunca reciben una URL dinámica.
- Sin bypass de HTML crudo no revisado ni interpolación de secretos por defecto.
- Acotar fuente, inputs, salida, profundidad de expresiones/dependencias, pasos
  y trabajo de helpers; detectar ciclos antes de generar salida parcial.
- Aislar contextos explícitos. I/O y obtención de secretos quedan fuera de la
  evaluación pura. Reloj, aleatoriedad y globals mutables son capacidades,
  no conveniencias implícitas.
- Producir diagnósticos tipados. Los errores al cliente dinámico no deben
  revelar rutas, datos ni detalles internos de helpers.

La [política aprobada de recursos](resources.md) exige techos finitos del motor,
presupuestos independientes por render, trabajo según tamaño y comprobaciones
cooperativas de cancelación. H2 debe revisar y probar cifras, contabilidad exacta
y frecuencia de checkpoints. Un timeout async normal no puede interrumpir con seguridad código
nativo bloqueante: el contrato puro debe prohibirlo. Aislamiento adicional para
ejecución de terceros requeriría un diseño independiente.

## Publicación estática y servicio dinámico

Confinar includes y salidas contemplando traversal, enlaces simbólicos,
colisiones de mayúsculas y cambios concurrentes. Nunca sobrescribir directorios
arbitrarios. Publicar solo assets explícitos, no fuentes `.fox`, archivos de
entorno, credenciales ni datos de build. Revisar CSP y política de assets del
sitio real: una salida estática todavía puede contener XSS o navegación insegura.

La integración dinámica necesita validación, política de proxies confiables,
TLS apropiado y autenticación/autorización de aplicación. Rate limiting, CSRF,
sesiones, aislamiento de caché y CSP requieren contratos propios; no deben
deducirse de `security_headers`.

## Criterio de verificación

H2/H3/H4 necesitan fixtures negativos de contextos peligrosos, violaciones de
capacidades, ciclos, agotamiento de recursos, escapes de rutas y publicación
de secretos. Incorporar fuzzing y revisión independiente antes de afirmaciones
relevantes de versión estable. Este PR de documentación no afirma que esa
revisión ni la suite de conformidad estén terminadas.
