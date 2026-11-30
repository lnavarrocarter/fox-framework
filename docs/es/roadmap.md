# Roadmap y milestones

[Guía](index.md) | [English](../en/roadmap.md)

## Secuencia de entrega

H1 sigue en revisión documental. H2 tiene [implementación experimental](engine.md)
en [#58](https://github.com/lnavarrocarter/fox-framework/issues/58); H3-H7 siguen
planificados. La alpha HTTP viene del PR #44. Ninguna rama completa el roadmap.

| Hito | Alcance | Dependencias | Seguimiento |
| --- | --- | --- | --- |
| H1 | Contrato bilingüe, arquitectura, lenguaje, seguridad y migración | Infraestructura Rust #44 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/4), [#45](https://github.com/lnavarrocarter/fox-framework/issues/45) |
| H2 | Parser/evaluador Fox restringido y renderizado estático/dinámico | H1 revisado y fixtures de conformidad | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/5), [#51](https://github.com/lnavarrocarter/fox-framework/issues/51) |
| H3 | Sitio estático real, composición, assets y CLI | H2 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/3), [#52](https://github.com/lnavarrocarter/fox-framework/issues/52) |
| H4 | Integración HTTP dinámica, controles web/API y observabilidad | H2; paralelo a H3 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/1), [#53](https://github.com/lnavarrocarter/fox-framework/issues/53) |
| H5 | Autenticación/autorización y persistencia | H4; primer adaptador elegido por caso real | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/2), [#54](https://github.com/lnavarrocarter/fox-framework/issues/54) |
| H6 | Streaming/WebSockets, agentes/IA y recuperación del ecosistema | H4; tareas concretas de datos pueden requerir H5 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/6), [#55](https://github.com/lnavarrocarter/fox-framework/issues/55) |
| H7 | Validación de compatibilidad, seguridad, paquete y primer release estable | H3 y H4; H1/H2 heredados | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/7), [#56](https://github.com/lnavarrocarter/fox-framework/issues/56) |

No convertir todo H5/H6 en prerrequisito del release sin acordar el alcance.
No inventar fechas ni anunciar rendimiento/cobertura antes de medirlos.

## Aceptación de H1

- [#46](https://github.com/lnavarrocarter/fox-framework/issues/46): visión y arquitectura actual/propuesta bilingües.
- [#47](https://github.com/lnavarrocarter/fox-framework/issues/47): contrato `.fox` revisable, separando decisiones de gramática propuesta.
- [#48](https://github.com/lnavarrocarter/fox-framework/issues/48): confianza, seguridad y requisitos de verificación futura.
- [#49](https://github.com/lnavarrocarter/fox-framework/issues/49): matriz de migración honesta e inicio rápido actual.
- [#50](https://github.com/lnavarrocarter/fox-framework/issues/50): navegación equivalente, enlaces locales, sitio estático y CI.

H1 se termina tras revisión y fusión, no solo al escribir documentos o abrir
un PR. La gramática propuesta requiere decisiones explícitas antes de H2.

## Revisión antes de implementar

Bindings/null/opcionales y la [paleta de tipos](types.md) están aprobados.
El [contrato de expresiones/dependencias](expressions.md) aprueba léxico escalar,
precedencia, referencias posteriores, rechazo estático de ciclos y orden
determinista de cálculos. Fijar fronteras léxicas restantes, notación numérica exacta,
API/formato de versión/presupuestos concretos de helpers, alias y `$` literal, reglas de contexto
HTML y composición. Definir fixtures de equivalencia estática/dinámica.
Registrar cambios aceptados en ambos idiomas antes de implementarlos.
La [política de registro/firmas/pureza de helpers](helpers.md) está aprobada;
no se promete aislamiento de código nativo.
La [política de recursos](resources.md) está aprobada: techos finitos del motor,
presupuestos independientes por render, trabajo contabilizado y cancelación
cooperativa. Cifras, costes exactos y API Rust no están fijados.

Al comenzar otros hitos, dividir sus issues generales en tareas acotadas con
dependencias reales y evidencia de aceptación. El plan no fusiona, publica
releases ni cierra automáticamente PRs npm obsoletos.
