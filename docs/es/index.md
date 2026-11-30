# Documentación de Fox

[English](../en/index.md)

Fox evoluciona hacia un framework Rust centrado en documentos web `.fox`, con
compilación estática y renderizado dinámico previstos desde el primer motor.
La versión actual `2.0.0-alpha.1` implementa HTTP y un CLI para proyectos Rust,
**no un motor de plantillas**.

## Guías

- [Inicio rápido: disponible hoy](getting-started.md)
- [Visión y alcance](vision.md)
- [Arquitectura: actual y propuesta](architecture.md)
- [Lenguaje Fox: especificación propuesta](fox-language.md)
- [Contrato aprobado de tipos](types.md)
- [Contrato aprobado de expresiones y dependencias](expressions.md)
- [Contrato aprobado de helpers Rust](helpers.md)
- [Política aprobada de recursos](resources.md)
- [Modelo de seguridad y requisitos de implementación](security.md)
- [Migración y compatibilidad](migration.md)
- [Roadmap y milestones de GitHub](roadmap.md)

## Estados de lectura

**Disponible** significa implementado en la alpha Rust. **Dirección aprobada**
significa una decisión de diseño aprobada, no una función implementada.
**Propuesto** identifica detalles de un borrador que deben revisarse antes de
implementarlos. **Planificado** identifica trabajo futuro, no terminado.

Los ejemplos `.fox` muestran sintaxis propuesta como texto, no ejemplos
ejecutables. El ejemplo Rust actual es [la aplicación HTTP](../../examples/hello.rs).
Las comprobaciones automáticas verifican archivos equivalentes y enlaces
locales, no la calidad de traducción ni la implementación de sintaxis propuesta.

Seguimiento: [H1 #45](https://github.com/lnavarrocarter/fox-framework/issues/45).
