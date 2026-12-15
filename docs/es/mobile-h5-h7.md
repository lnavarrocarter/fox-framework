# Aceptación móvil y contrato H5-H7

[Guía](index.md) | [English](../en/mobile-h5-h7.md)

## Alcance elegido por el propietario

El propietario eligió Safari en iPhone real y Chrome en Android real, usando
el motor Fox compartido, no aplicaciones nativas. Tiene ambos dispositivos.
Preparar un artefacto descargable e instrucciones; no abrir aquí un servidor
LAN, fusionar, publicar ni desplegar.

H5 usa un editor de contenido como primera aplicación real: usuarios locales,
roles, sesiones de servidor y SQLite. H6 incluye inicialmente SSE, WebSockets
y generación de datos tipados con API compatible con OpenAI configurable,
incluido un proveedor local y modelo elegido explícitamente. Otras integraciones
históricas quedan separadas. Son direcciones aprobadas, no afirmaciones de
implementación.

## Evidencia en dispositivos reales

[#81](https://github.com/lnavarrocarter/fox-framework/issues/81) entrega fixtures
públicos, resultados nativos esperados, el Worker Rust WASM real, una página
de pruebas y un reporte versionado ligado a hashes de fuentes y assets.

Comprobar arranque, paridad nativo/WASM, contratos, datos Unicode escapados,
entradas inválidas, recuperación, cancelación/recreación, layout responsive e
interacción manual táctil/teclado. Registrar diagnósticos acotados, no contenido
del usuario, credenciales, identificadores del dispositivo ni una huella
completa del navegador. Separar resultados automáticos de la declaración del
operador de usar un dispositivo físico. Chromium desktop, viewport móvil
emulado y WebKit desktop no completan aceptación física iOS/Android.
Un reporte de navegador no es atestación de hardware.

El propietario ejecuta el artefacto en su equipo y devuelve ambos reportes.
H7 sigue pendiente si falta un reporte, falla, está desactualizado o no se ha
revisado. Un build verde por sí solo no hace pasar este gate.

## H5: identidad, permisos y persistencia

[#82](https://github.com/lnavarrocarter/fox-framework/issues/82) introduce un
adaptador nativo opcional. El motor puro y WASM core-only no deben adquirir
dependencias de base de datos, cliente HTTP, passwords ni sistema operativo.

Usar Argon2id y aleatoriedad criptográfica mantenidos, queries SQLite
parametrizadas, transacciones, versión de esquema explícita, límites finitos
de espera/trabajo/concurrencia y trabajo bloqueante fuera del executor.
Retener capacidad hasta que termine realmente el trabajo nativo, incluso
con cancelación. Guardar hashes de tokens de sesión, no tokens bearer;
expirar/revocar sesiones y rechazar usuarios deshabilitados o permisos
revocados actualmente. Errores/logs no exponen passwords, tokens, hashes,
SQL, rutas de base de datos ni contenido privado.

Usar cookies seguras HttpOnly host-only, política SameSite explícita y controles
de Origin configurado exacto y CSRF en mutaciones. No confiar implícitamente
en headers de proxy. Cualquier modo inseguro de desarrollo debe ser explícito,
solo loopback y con nombre de cookie distinto al modo seguro. Sin administrador
automático ni credenciales incrustadas en fuentes.

[#83](https://github.com/lnavarrocarter/fox-framework/issues/83) ejercita el
adaptador en un editor real renderizado por Fox. Owner administra usuarios
y publicación; editores crean/editan sus propios borradores; lectores ven
solo contenido publicado. Comprobar permisos dentro de operaciones
transaccionales, no solo en UI/middleware. Probar aislamiento entre usuarios,
login/logout/expiración/revocación, rechazo CSRF/Origin, persistencia al reiniciar
y actualizaciones concurrentes. Bootstrap explícito del primer owner;
no publicar contenido automáticamente.

## H6: tiempo real y generación tipada

[#84](https://github.com/lnavarrocarter/fox-framework/issues/84) agrega SSE y
WebSockets opt-in. Preservar la API Response de cuerpo completo y HTTP por
defecto. Acotar colas, eventos/frames/mensajes, trabajo total, concurrencia
y duración. Propagar desconexión/apagado sin conexiones upgrade huérfanas.
Validar handshake WebSocket y política Origin explícita exacta; usar una
implementación de protocolo mantenida. Probar wire real, backpressure, rechazos
y apagado. Completar el future de respuesta no demuestra entrega del stream.

[#85](https://github.com/lnavarrocarter/fox-framework/issues/85) agrega un
adaptador HTTP opcional con endpoint/modelo explícitos, límites de
prompt/esquema/bytes remotos/tiempo/concurrencia, errores y secretos sanitizados,
sin redirects/reintentos automáticos y configuración explícita de desarrollo
HTTP solo local. Probar un proveedor simulado local, sin credenciales ni
llamadas reales.

La salida del modelo es JSON no confiable. Reusar `Engine::data_schema` y
`Engine::validate_data` antes de renderizar componentes Fox registrados y
confiables. No ejecutar automáticamente `.fox`, scripts, herramientas ni
loops autónomos generados. Parsear JSON no vuelve confiable una plantilla
propuesta por el proveedor. Contenido parcial transmitido no omite validación
final.

## H7: preparación, no publicación

[#86](https://github.com/lnavarrocarter/fox-framework/issues/86) sigue
compatibilidad y exclusiones explícitas, revisión de seguridad de las nuevas
fronteras, paquetes distribuibles, documentación, aplicaciones de referencia,
política de soporte y evidencia de fuentes/assets exactos en revisión.
Evidencia ausente significa fallo o gate pendiente, nunca éxito por defecto.

No se autorizó subir versión estable, lanzar releases, enviar a tiendas ni
desplegar. El trabajo H3–H6 en que se basa este contrato está fusionado.
Adaptadores históricos sin portar siguen documentados como no portados.
