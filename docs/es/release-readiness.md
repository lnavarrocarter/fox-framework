# Política de soporte y evidencia H7

[Guía](index.md) | [English](../en/release-readiness.md)

Fox sigue `2.0.0-alpha.1`, sin fusionar ni publicar. Preparar H7 no autoriza
versión estable, merge, publicación de paquetes, despliegue ni envío a tiendas.
El primer alcance es el [contrato móvil/H5/H6](mobile-h5-h7.md), no compatibilidad
con todos los adaptadores históricos 1.x.

## Fronteras soportadas y diferidas

El toolchain Rust fijado es la base de build/test; WASM core-only es otro target.
Las features nativas `auth`, `streaming` y `ai` no dan capacidades a plantillas
ni al motor de navegador. SQLite es el primer adaptador de identidad/datos;
datos tipados compatibles con OpenAI son la primera integración de modelos.
Otros proveedores/bases, herramientas autónomas, caché/eventos/plugins, TLS/HTTP2,
widgets móviles nativos, tiendas y despliegues quedan fuera del alcance elegido.

No prometer versiones mínimas iOS/Android/navegador ni rendimiento/SLA antes de
tener evidencia real. Registrar versiones probadas, no inferir rangos.
Ver [aceptación móvil](mobile-acceptance.md), [auth](auth.md),
[tiempo real](realtime.md), [IA](ai.md) y [matriz de migración](migration.md).
Cambios incompatibles alpha deben documentarse. Plazos de mantenimiento estable
y garantías de deprecación necesitan una política de release aprobada aparte.

## Gate de evidencia

`scripts/release_gate.py` comprueba evidencia sin modificar ni publicar.
Sin inputs necesarios imprime `pending`, sale3 y nunca declara éxito.
Exige:

- Commit exacto y SHA256 de fuentes obtenido independientemente de provenance
  CI confiable, no copiado de un reporte de navegador no confiable. En pull
  requests el job móvil hace checkout del commit head del PR, no del commit de
  merge sintético de GitHub, así que su provenance coincide con `head_sha`.
- Ambos reportes físicos, artefacto/fuentes/assets limpios coincidentes,
  declaraciones separadas de táctil/teclado/orientación y hashes originales
  revisados de los reportes.
- Revisión explícita del owner de compatibilidad, seguridad, soporte y
  aplicaciones de referencia para ese mismo commit.
- Metadata real GitHub de runs Rust/docs, jobs requeridos exitosos, despliegue
  omitido y artefactos WASM/fuzz/móvil/auditoría de dependencias/Pages no expirados.

```sh
python3 scripts/release_gate.py
python3 scripts/release_gate.py --commit "$COMMIT" --source-sha256 "$SOURCE_SHA256" \
  --artifact "$ARTIFACT" --ios-report "$IPHONE" --android-report "$ANDROID" \
  --mobile-reviews "$MOBILE_REVIEWS" --owner-review "$OWNER_REVIEW" \
  --rust-run "$RUST_RUN" --docs-run "$DOCS_RUN"
```

La primera invocación sale no-cero intencionalmente. JSON de revisión owner usa
`format_version: 1`, `source_commit`, `scope: "selected-h5-h6"`,
`publication_authorized: false` y objetos `compatibility`, `security`,
`support_policy`, `reference_apps`, cada uno con `status: "accepted"` y
`reference` explícita. Son registros humanos responsables, no atestación
criptográfica de identidad ni hardware. No fabricar aceptación para pasar.

Cambiar fuentes invalida evidencia anterior. Pasar solo significa completar
evidencia elegida; no realiza publicación. Revisión, pruebas negativas, fuzzing
acotado y controles de dependencias aportan evidencia, no certificación de
seguridad ni prueba de migración histórica completa.
