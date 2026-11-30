# Arquitectura

[Guía](index.md) | [English](../en/architecture.md)

## Arquitectura HTTP disponible

```text
TcpListener -> Hyper HTTP/1.1 -> límites de cuerpo/plazo -> router Fox
            -> middleware async -> handler -> respuesta HTTP completa
```

`FoxFactory` crea instancias independientes de `App`. `App::bind` devuelve un
`Server` realmente enlazado, que acepta conexiones y espera su finalización.
Los closures capturan el estado; no existe singleton global. `Next` es una
continuación de middleware de un solo uso. Ver [código actual](../../src/lib.rs).

La alpha almacena cuerpos y respuestas completos en memoria. No incluye
streaming, HTTP/2, WebSocket ni TLS. H2 añade compilación/renderizado de
plantillas como módulo separado.

## Arquitectura experimental del motor

```text
fuente .fox -> parser -> AST de documento/expresiones -> validación semántica
            -> evaluación pura acotada + helpers registrados
            -> renderer consciente del contexto -> HTML
```

El parser debe separar declaraciones de HTML, conservar ubicaciones e
identificar contextos de interpolación. La validación debe detectar inputs
faltantes, sintaxis no soportada, helpers desconocidos y ciclos antes de generar
resultado. Ni sustituciones por regex ni un runtime JavaScript definen el lenguaje.

El mismo evaluador/renderer debe servir ambos modos desde H2:

| Modo | Origen del contexto | Resultado |
| --- | --- | --- |
| Estático | Datos explícitos de build | HTML para el generador de sitios de H3 |
| Dinámico | Datos explícitos por render | HTML para la integración HTTP de H4 |

Obtener datos, autenticar y consultar bases corresponde a la aplicación,
fuera de la evaluación pura de plantillas. Los helpers reciben valores
explícitos y deben cumplir su contrato revisado de capacidades y recursos.

## Separación de responsabilidades

H2 comprende parsing, evaluación, renderizado y diagnósticos. H3 comprende
descubrimiento del sitio, assets, rutas, aislamiento de salida y CLI build/preview.
H4 comprende integración HTTP y controles web/API. El [módulo del motor](engine.md)
implementa la primera entrega vertical H2; las integraciones H3/H4 son futuras.

Un diseño futuro puede cachear documentos parseados inmutables. Los contextos
por solicitud nunca deben filtrarse entre renders; cachear respuestas es otra
funcionalidad. H1 no fija crates, firmas de traits ni ABI de helpers.

Ver [lenguaje](fox-language.md) y [seguridad](security.md).
