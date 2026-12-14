# Artefacto de aceptación móvil física (#81)

[Guía](index.md) | [English](../en/mobile-acceptance.md)

Alcance: **Safari en iPhone físico y Chrome en Android físico**, con el motor
Rust compartido en un Worker de módulos. No apps nativas, WebViews, emulación,
certificación, publicación ni despliegue. El propietario dispone de ambos.
Ver el [contrato de aceptación](mobile-h5-h7.md). H7 sigue **pendiente** hasta
la revisión del propietario de evidencia coincidente de ambos teléfonos físicos.

## Generar la descarga

Desde el checkout revisado, con toolchain Rust fijado, target WASM,
Python 3.11+ y la versión exacta de `wasm-bindgen-cli` de `Cargo.lock`
([preparación](wasm.md)):

```sh
python3 scripts/mobile.py build
python3 -m unittest discover -s scripts -p test_mobile.py -v
CHROME_BIN=/usr/bin/chromium node scripts/mobile_smoke.mjs
```

Los entregables son `target/fox-mobile-acceptance.zip` y
`target/fox-mobile-acceptance.zip.sha256`. Transferir/descargar ambos al ordenador
del propietario mediante el mecanismo confiable existente; este comando **no**
publica, escucha ni despliega. El smoke no deja servidores activos.
Node 22+ es solo para automatización, no para el teléfono ni servidor del artefacto.

El build por defecto contiene `sourceProvenance.sourceState: "unverified"` y
ningún commit: es **solo smoke y el validador de aceptación lo rechaza**, aunque
todas las pruebas pasen. El builder nunca ejecuta Git ni infiere limpieza.
Tras verificar independientemente un commit limpio, el padre obtiene su huella
con `python3 scripts/mobile.py source` y proporciona un JSON de procedencia
fuera de fuentes seguidas, por ejemplo bajo `target/`:

```json
{
  "schemaVersion": 1,
  "sourceState": "clean",
  "sourceCommit": "FULL_40_CHARACTER_LOWERCASE_COMMIT",
  "sourceSha256": "SHA256_FROM_CLEAN_REVIEWED_SOURCE_SNAPSHOT"
}
```

Ejecutar `python3 scripts/mobile.py build --provenance target/mobile-source.json`.
El hash debe coincidir con las entradas actuales y permanecer sin cambios durante
la compilación. Es una **declaración externa del padre**, no una comprobación
independiente de Git por el builder. Nunca declarar limpia una copia modificada.

El ZIP contiene únicamente assets públicos revisados, referencias nativas
generadas, hashes del manifiesto, `RUN.txt` bilingüe y servidor Python autónomo.
Excluye checkout, configuración Cargo, bases de datos, credenciales, fuentes
salvo JavaScript/plantillas públicas necesarias y perfiles/informes de navegador.
No agrega CDN externo, proveedor ni dependencia de framework.

El builder ejecuta el adaptador nativo real para Unicode/escape/features vacías,
JSON inválido, tipos erróneos, URLs rechazadas y límite de entrada cruda. Compila
WASM real, exporta el contrato nativo con un ejemplo que usa la API existente e
incluye la prueba nativa de composición (contratos, errores tipados, límites
compartidos, cancelación cooperativa y recuperación). Si cambia una fuente
durante la compilación, aborta: repetir con un checkout estable.

El manifiesto registra versión de esquema, SHA-256 de fuentes y hash agregado,
versiones de compilador/bindings, tamaño/SHA-256 de cada asset público y hash
del servidor. `artifactId` es SHA-256 del JSON canónico sin ese campo.
Las rutas locales del checkout/herramientas se remapean y comprueban para evitar
filtraciones en assets compilados. Rutas/orden/metadatos del ZIP son fijos:
iguales entradas/herramientas producen el mismo ZIP (repetición comprobada
localmente, no certificación multiplataforma). Los checksums vinculan evidencia,
**no autenticidad**: distribuir
el checksum por un canal confiable y compararlo con la copia revisada.

## Ejecutar solo en equipos del propietario

Verificar el ZIP antes de extraer:

```sh
sha256sum -c fox-mobile-acceptance.zip.sha256
unzip fox-mobile-acceptance.zip
cd fox-mobile-acceptance
python3 serve.py --verify-only
```

El propietario puede probar primero `python3 serve.py` y abrir
`http://127.0.0.1:8000/` para validar el harness de escritorio. Para los teléfonos,
**solo en su ordenador**, habilitar explícitamente su LAN confiable:

```sh
python3 serve.py --bind 0.0.0.0 --port 8000
```

Abrir `http://DIRECCION_LAN_ORDENADOR:8000/` en Safari del iPhone y Chrome del
Android, en la misma red local confiable. Restringir cualquier excepción del
firewall a esa red; no habilitar redirección del router ni túneles públicos.
Detener con Ctrl-C. No se requiere ni autoriza listener/LAN/despliegue público
en el entorno de desarrollo. `file://` no ejecuta el Worker de módulos.

El servidor verifica manifiesto, su propio archivo y **todos** los bytes públicos
antes de escuchar; sirve solo esa allowlist en memoria, sin listado, uploads,
API ni fallback hacia el checkout. No registra peticiones/IPs. Es para esta
prueba local acotada, no producción ni redes no confiables.

HTTP LAN suele carecer de `crypto.subtle`. El harness funciona y registra
`unavailable-no-subtlecrypto`, sin inventar verificación. Cuando está disponible,
hashea assets descargados por separado contra el manifiesto descargado; no
demuestra autenticidad independiente, defensa contra servidor malicioso ni
identidad de cada fetch ejecutado. El servidor Python verificado e inmutable
comprueba los bytes servidos localmente. Integridad de transporte no es evidencia
de dispositivo físico.

## Ejecutar y devolver dos informes

En **cada teléfono**:

1. Tocar **Ejecutar pruebas**. Confirmar que todas pasan: arranque del Worker
   Rust WASM real, paridad exacta HTML/contrato nativo, Unicode/escape, entradas
   inválidas/errores, límites/recuperación, composición nativa, terminar/recrear
   Worker y ajuste del shell al viewport actual. Terminar desde el host no
   demuestra interrupción de WASM síncrono mediante mensaje del mismo hilo.
2. Tocar el campo público y abrir teclado en pantalla. Escribir exactamente
   `Fox é 🦊`; tocar **Renderizar** y comprobar título del preview.
   No se renderiza texto arbitrario/privado ni se incluye en el informe.
3. Comprobar vertical **y** horizontal. Controles y preview deben ser legibles,
   desplazables y operables sin desbordamiento horizontal ni foco atrapado.
   Medir el shell automáticamente no certifica la salida ni interacción.
4. Seleccionar explícitamente teléfono/navegador físico. Introducir solo versiones
   numéricas del SO/navegador y marcar por separado dispositivo físico,
   tacto, teclado en pantalla y orientaciones únicamente si se realizaron con éxito.
5. Descargar JSON con los controles de descarga/compartir del teléfono.
   Conservar ambos archivos separados y entregarlos con checksum del ZIP.
   Si Safari muestra JSON sin guardarlo, usar compartir/guardar en Archivos.

Reejecutar reinicia declaraciones y exige repetir comprobaciones manuales.
No sustituir declaración humana por automatización de escritorio. Un informe
no prueba la veracidad de lo declarado: el propietario debe revisarlo aparte.

## Evidencia y condición de aceptación

El esquema v1 registra hashes de artefacto/fuentes/assets esperados, pruebas
nombradas y acotadas con pass/fail y errores genéricos, milisegundos totales,
capacidad/resultado de verificación y declaración del operador **separada**.
No registra UA completo, IPs, identificadores/nombres de dispositivo, texto
arbitrario, HTML, navegación, credenciales ni excepciones/consola crudas.
Versiones numéricas opcionales; texto inválido pasa a `null`. No se suben informes.

`acceptanceGate` permanece siempre en `pending-owner-review`; ni UA, viewport
ni pruebas verdes pueden aprobarlo. `target/mobile-desktop-smoke.json` es
evidencia explícita del harness de escritorio, no informe físico. El smoke
reutiliza el helper CDP compartido, prueba shell en escritorio/vertical/horizontal,
layout de salida con paridad nativa, recuperación tras fallo de arranque y
ausencia de SubtleCrypto sin afirmar pruebas reales de LAN ni teléfonos.

El propietario compara identidades de artefacto/fuentes/assets de ambos informes
con el ZIP revisado, inspecciona pruebas y declaraciones físicas/manuales y
registra su revisión por separado. Evidencia ausente, obsoleta, fallida o sin
revisar mantiene H7 pendiente. No establece perfiles de memoria, hardware mínimo,
todas las versiones Safari/Chrome ni preparación para tiendas de apps.

## Validador reutilizable para la condición del padre

Usar `scripts/mobile_report.py`, sin duplicar estas reglas. API (con `scripts`
en la ruta de búsqueda de módulos Python):

```python
validate_reports(
    artifact_dir, {"ios-safari": ios_path, "android-chrome": android_path},
    review_file, expected_commit=clean_commit,
    expected_source_sha256=clean_source_hash,
)
```

Devuelve metadatos acotados de evidencia revisada, incluidos SHA-256 de ambos
archivos originales y del archivo de revisión. Falla con `MobileReportError`
y código genérico. Establece evidencia móvil revisada, no toda la condición
H7 ni veracidad independiente del hardware.

El informe v1 usa `sourceCommit`, `sourceState`, `artifactId`, `sourceSha256`,
`expectedAssetHashes`, `automatedStatus` y `checks` (`name`/`status`).
Los nombres requeridos se exportan como `mobile_report.REQUIRED_CHECKS`.
`operatorAttestation` contiene `declaredDevice` (`iphone-safari` o `android-chrome`),
booleanos separados `physicalDevice`, `touchInteraction`, `softwareKeyboard`,
`portraitLandscape`, `publicTextRendered`, y strings numéricos anulables
`osVersion`/`browserVersion`. La condición exige todos los booleanos exactamente
true; descargar el informe no los marca automáticamente. Otros campos acotados:
`issue: 81`, `elapsedMs`, `hardwareAttestation: "not-inferred"`,
`browserAssetVerification` y `acceptanceGate: "pending-owner-review"`.

El **archivo de revisión del propietario separado** tiene esta forma v1:

```json
{
  "schemaVersion": 1,
  "artifactId": "REVIEWED_ARTIFACT_ID",
  "sourceCommit": "FULL_40_CHARACTER_LOWERCASE_COMMIT",
  "reviewedReports": {
    "ios-safari": {"sha256": "ORIGINAL_IPHONE_REPORT_FILE_SHA256", "reviewed": true},
    "android-chrome": {"sha256": "ORIGINAL_ANDROID_REPORT_FILE_SHA256", "reviewed": true}
  }
}
```

Son hashes de **bytes descargados originales**, no JSON serializado de nuevo.
No generar revisión positiva automáticamente desde pruebas aprobadas.

```sh
python3 scripts/mobile_report.py \
  --artifact target/mobile-acceptance \
  --expected-commit "$CLEAN_COMMIT" \
  --expected-source-sha256 "$CLEAN_SOURCE_SHA256" \
  --ios-report "$IPHONE_REPORT" --android-report "$ANDROID_REPORT" \
  --reviews "$OWNER_REVIEW"
```

El CLI imprime JSON (`accepted`, versión, identidades/hashes revisados o error
genérico); exit 0 acepta evidencia, exit 1 rechaza. Commit/hash esperados deben
provenir del snapshot limpio comprobado independientemente por el padre, no de
informes no confiables. Rechaza procedencia modificada/no verificada u obsoleta,
fuentes/commit/assets distintos, pruebas ausentes/fallidas, plataformas erróneas,
falta de declaraciones físicas/tacto/teclado/orientaciones/texto público, metadatos
privados adicionales y revisión ausente o con hash distinto. La ausencia de
SubtleCrypto está permitida y permanece explícita; nunca se transforma en
verificación de navegador aprobada.
