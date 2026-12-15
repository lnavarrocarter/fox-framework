# Autenticación local y editor SQLite

[Guía](index.md) | [English](../en/auth.md)

La característica nativa opcional `auth` implementa el alcance H5 elegido por
el propietario: usuarios locales, sesiones del servidor y contenido SQLite.
No añade autenticación, contraseñas, SQLite ni dependencias del sistema operativo
al motor/WASM sin características. Forma parte de la beta; no es una declaración
de preparación para producción o de aceptación H7. No incluye registro público,
OIDC, recuperación, ORM, nube ni administrador automático.

## Configuración y confianza

Usa `Auth::open(AuthConfig::secure(ruta_privada, "https://editor.example"))`.
El origen debe ser canónico y exacto, sin rutas, barra final, credenciales,
consulta ni fragmento. La cookie predeterminada es
`__Host-fox-session; Path=/; Secure; HttpOnly; SameSite=Strict`, sin Domain.
La aplicación debe proporcionar TLS real. Fox no deduce transporte seguro,
origen externo, identidad ni dirección del cliente desde cabeceras reenviadas.

El constructor separado `AuthConfig::loopback_development` acepta solamente
orígenes HTTP con IP literal de loopback, comprueba el peer TCP real en cada
solicitud y utiliza otra cookie: `fox-dev-session`, sin Secure. Enlaza también
el servidor a loopback. Este modo explícito no sirve para LAN, escucha pública
ni despliegue. Los nombres DNS `localhost` se rechazan deliberadamente aquí.

Crea el directorio padre con permisos privados; guarda la base de datos, su
journal y sus copias fuera de las raíces públicas/estáticas. El adaptador no
cifra SQLite ni protege frente a quien pueda modificar sus archivos. Usa un
sistema de archivos persistente con bloqueo SQLite correcto. La versión de
esquema 1 es explícita: se rechazan versiones desconocidas, tablas incompatibles
y bases no vacías sin versión. No hay migraciones destructivas implícitas. Abrir
una base con un [almacén de sesiones](#almacenes-de-sesiones) externo aplica la
única migración, aditiva, a la versión 2 (una columna `users.session_epoch`);
las versiones anteriores de Fox no pueden abrir una base en versión 2. SQLite
por defecto nunca migra.

## Flujo de solicitudes

1. `challenge(&request)` exige el Origin configurado exacto. Devuelve
   `Session::set_cookie()` en Set-Cookie y `csrf_token()` en JSON del mismo origen.
   El desafío anónimo caduca en cinco minutos.
2. `login(&request, nombre, contraseña)` exige esa cookie, Origin exacto y una
   única cabecera `X-Fox-CSRF` con el token del desafío. El éxito elimina el
   desafío y devuelve una cookie de sesión y un token CSRF nuevos. Todas las
   respuestas de sesión/autenticadas deben incluir `Cache-Control: no-store`.
   Nunca pongas secretos en URL, logs o diagnósticos.
3. Usa `authenticate(&request)` para lecturas y
   `authorize_mutation(&request)` para escrituras. Este último exige Origin
   exacto, cookie y cabecera CSRF de sesión. Se rechazan credenciales ausentes,
   duplicadas, incorrectas, caducadas o revocadas. El adaptador no monta rutas
   ni modifica middleware o `Request`.
4. Pasa el `Principal` o `Mutation` opaco a las operaciones de persistencia.
   `Principal::user()` es una instantánea para presentación, **no autoridad**.
   Cada operación comprueba caducidad y revocación de la sesión en el almacén
   de sesiones y luego recarga usuario habilitado y rol dentro de su
   transacción. No se puede fabricar una capacidad desde `User` ni
   transferirla entre adaptadores abiertos independientemente.
5. `logout(&mutation)` elimina la sesión y devuelve Set-Cookie para borrarla.
   El propietario puede revocar todas las sesiones de un usuario mediante
   `revoke_sessions`. Deshabilitar también las elimina; rehabilitar no las
   recupera. Los cambios de rol afectan la próxima operación, incluso con
   capacidades obtenidas previamente.

Utiliza un `Auth` propio y clonable por aplicación. La duración absoluta
predeterminada es de ocho horas, sin renovación deslizante; `AuthLimits` permite
entre un segundo y 30 días. Los desafíos duran cinco minutos. Las sesiones
caducadas se rechazan inmediatamente y se limpian al emitir desafíos. Los
desafíos anónimos pendientes están limitados por `AuthLimits::pending_challenges`
(10.000 por defecto): al llenarse se expulsa el más antiguo, así que una
inundación de desafíos no bloquea nuevos logins ni elimina sesiones autenticadas.

Las contraseñas de cuentas nuevas tienen 12–1.024 bytes UTF-8; el login también
limita a 1.024 bytes. Los nombres distinguen mayúsculas y admiten 1–64 bytes
ASCII alfanuméricos/`-_.`. Se usan Argon2id mantenido con parámetros predeterminados
y sales nuevas del generador criptográfico del sistema. Los usuarios inexistentes
verifican un hash ficticio precalculado del mismo coste; usuarios deshabilitados
y credenciales incorrectas devuelven el mismo `AuthError::BadCredentials`.
Los fallos de aleatoriedad rechazan la operación. Cada token de sesión y CSRF
tiene 256 bits aleatorios; sólo se guardan sus resúmenes SHA-256. La comparación
de resúmenes es de tiempo constante. Secretos/configuración/capacidades no
implementan Debug y los errores tipados sanitizados no incluyen detalles privados.

`AuthLimits::max_work` admite cuatro cierres nativos por defecto, incluidos los
que esperan la conexión SQLite propia. El hash y la verificación Argon2id se
ejecutan entre pasos cortos de base de datos, nunca con la conexión o una
transacción de escritura tomadas; el paso siguiente vuelve a comprobar desafío,
cuenta y hash antes de escribir. Argon2id y SQLite usan `spawn_blocking`,
no workers asíncronos. La saturación devuelve `Busy` inmediatamente. Cancelar
la espera asíncrona no libera capacidad antes de terminar el cierre nativo.
Una conexión serializa el trabajo de cada adaptador; las transacciones coordinan
también conexiones/procesos independientes. La espera SQLite predeterminada es
de dos segundos y admite hasta 30. Una transacción nativa puede completarse
después de una desconexión/timeout HTTP: cancelar no garantiza rollback.
Reconcilia estado/revisiones antes de reintentar. Limita por separado los intentos
de login/desafío; limitar concurrencia no impide fuerza bruta. La referencia usa
el limitador acotado de Fox basado en la IP real del peer.

## Almacenes de sesiones

Las sesiones y los desafíos de login pendientes viven tras el trait público
`auth::SessionStore`; usuarios, roles y contenido siguen siempre en SQLite. El
almacén por defecto es la tabla `sessions` de la misma base, con el
comportamiento descrito arriba. Para compartir sesiones entre instancias, pasa
otro almacén al construir la configuración:

```rust
let config = AuthConfig::secure(path, "https://editor.example")
    .session_store(fox_redis::RedisSessionStore::new(redis, "auth")?);
let auth = Auth::open(config).await?;
```

`fox-redis` ofrece `RedisSessionStore` tras su feature `sessions` (ver
[Redis](redis.md#sesiones-de-auth)). Un almacén recibe solo valores
`TokenDigest`, los digests SHA-256 de los tokens, cuyo `Debug` oculta los
bytes; los tokens en claro nunca salen de `Auth`. Nunca debe devolver
registros caducados, debe acotar los desafíos pendientes y debe hacer atómico
`promote` (consumir el desafío y crear la sesión), de modo que un desafío
inicie sesión como mucho una vez. Los fallos del backend se traducen a
`AuthError::Internal`, o `Busy` si está saturado.

Con SQLite por defecto, la comprobación de la sesión, la recarga del usuario y
cualquier cambio de sesiones (rotación en el login, logout, revocación,
deshabilitar) comparten una transacción, como antes. Cada login, comprobación
de sesión y operación toma un permiso de `AuthLimits::max_work`, sea cual sea
el almacén, así que un login no puede fallar con `Busy` después de consumir su
desafío. Un almacén externo aún puede fallar de forma ambigua al consumirlo
(ver [Redis](redis.md#sesiones-de-auth)).

Con un almacén externo, la revocación sigue siendo autoritativa en SQLite
mediante una época de sesión por usuario:

- cada sesión guarda la época del usuario, leída junto con el hash de la
  contraseña en el login, y cada solicitud recarga el usuario desde SQLite y
  rechaza una sesión cuya época no sea la actual;
- deshabilitar una cuenta y `revoke_sessions` avanzan la época en la misma
  transacción que el cambio. Un login que leyó la cuenta antes termina con una
  sesión rechazada desde su primer uso, y rehabilitar la cuenta no recupera
  ninguna sesión antigua;
- borrar después las sesiones del usuario del almacén es solo limpieza. Si
  falla, o la solicitud se cancela tras confirmar, `set_user` y
  `revoke_sessions` siguen teniendo éxito (un evento de aviso con target
  `fox::auth` registra el fallo), y las entradas caducan solas;
- `logout` borra la sesión del almacén activo. Abrir una base con un almacén
  externo también borra todas las filas de la tabla `sessions` de SQLite, que
  esa configuración nunca lee, para que volver al almacén por defecto no pueda
  revivir una sesión revocada entretanto.

El login compara en tiempo constante el digest CSRF del desafío antes de
verificar la contraseña, y el almacén lo vuelve a comprobar de forma atómica al
promoverlo.

`tests/support/session_conformance.rs` es una suite compartida que ejercita un
`Auth` real contra un almacén: rotación, CSRF, desafíos de un solo uso con
concurrencia, revocación, el límite de pendientes y la caducidad.
`tests/sessions.rs` la ejecuta contra SQLite y un almacén en memoria, y
`fox-redis` contra Redis.

## Operaciones de contenido y permisos

| Rol | Lectura | Escritura | Administración |
| --- | --- | --- | --- |
| Owner | Todos los posts | Borradores y publicación/despublicación explícita | Usuarios, roles, deshabilitación y revocación |
| Editor | Publicados y borradores propios | Crear/actualizar sólo borradores propios no publicados | Ninguna |
| Reader | Sólo publicados | Ninguna | Ninguna |

`bootstrap_owner(nombre, contraseña)` es la única creación inicial del
propietario. La llama explícitamente un operador privilegiado y rechaza
atómicamente **cualquier** tabla de usuarios no vacía. No se puede quitar el rol
ni deshabilitar al último propietario habilitado. `create_user`, `set_user`,
`users` y `revoke_sessions` son exclusivos de propietarios.

`create_draft`, `update_draft`, `publish` y `posts` autorizan dentro de sus
transacciones, no sólo en HTTP/interfaz. Los títulos no están en blanco y tienen
como máximo 200 bytes UTF-8; el cuerpo de texto plano, 65.536 bytes. Nada se publica
automáticamente ni se ejecuta como Fox/HTML/SQL. Actualizaciones/publicación exigen
la revisión esperada; los conflictos devuelven `Conflict` atómicamente. Primero
hay que despublicar para editar contenido publicado. Actualizar un borrador
que quien llama no puede ver (el de otro editor) devuelve `NotFound`, igual que
un identificador inexistente.
`posts(principal, after_id)` devuelve hasta 50 posts visibles ordenados por ID;
`users(principal, after_id)`, hasta 200 usuarios. Continúa después del último ID.
Usa el escape del motor al renderizar estos valores.

## Ejecutar la aplicación de referencia real

Desde el checkout y Bash, elige tu propio nombre y secreto; no existen
credenciales predeterminadas. No actives trazado del shell. Estos comandos
inician **sólo desarrollo en loopback**, no un despliegue:

```sh
umask 077
mkdir -p .local
export FOX_EDITOR_DB="$PWD/.local/editor.sqlite"
export FOX_EDITOR_ORIGIN="http://127.0.0.1:38080"
read -r -p "First owner login name: " FOX_BOOTSTRAP_USER
export FOX_BOOTSTRAP_USER
read -r -s -p "First owner password (12–1024 bytes): " bootstrap_secret
printf '\n'
printf '%s\n' "$bootstrap_secret" |
  cargo run --locked --features auth --example content_editor -- --bootstrap-owner
unset bootstrap_secret FOX_BOOTSTRAP_USER
cargo run --locked --features auth --example content_editor
```

El secreto entra por stdin, no por argv, código fuente o logs. Bootstrap termina
sin iniciar servidor; un segundo intento falla. Visita el origen configurado
exacto y detén con Ctrl-C para drenar el servidor.

La referencia compila plantillas `.fox` confiables incluidas en el código con
`EngineBuilder` y renderiza datos reales filtrados por permisos con
`HttpRenderer`. Cambian los controles según el rol, pero la persistencia vuelve
a comprobar todos los permisos. El host añade únicamente una etiqueta fija y
revisada para `/editor.js` después del renderizado; Fox sigue prohibiendo scripts
ejecutables en plantillas y el texto privado nunca se convierte en código.
Sirve ese script fijo con CSP restrictiva de mismo origen, sin recursos externos.
Todos los formularios con secretos tienen fallback POST para que JavaScript
deshabilitado/roto no envíe contraseñas en consultas URL.

La interfaz muestra cuatro posts completos por página con navegación por cursor,
IDs y revisiones para cambios explícitos. El propietario crea usuarios, cambia
permisos, revoca sesiones y fija publicación; nada se publica automáticamente.
`GET /api/posts?after=ID` autenticado devuelve hasta 50 posts filtrados.
Las mutaciones son POST JSON en `/auth/challenge`, `/auth/login`, `/auth/logout`,
`/api/users`, `/api/users/:id`, `/api/users/:id/revoke`, `/api/posts`,
`/api/posts/:id` y `/api/posts/:id/publication`.

El navegador guarda sólo CSRF en sessionStorage por pestaña; la cookie de sesión
sigue siendo HttpOnly. Vuelve a autenticarte en otra pestaña o si pierdes CSRF.
La reautenticación crea otra sesión; las demás siguen válidas hasta logout,
revocación o caducidad. Esta referencia pequeña no incluye recuperación, cambio
de contraseña, texto enriquecido, paginación completa de usuarios en interfaz,
subida de archivos, reintentos automáticos ni servicio público de publicación.

## Validación enfocada

```sh
cargo test --locked --features auth --lib --test auth --example content_editor
cargo clippy --locked --features auth --lib --test auth --example content_editor -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --features auth --no-deps
```

Las pruebas cubren HTTP real en loopback efímero, login/rotación de cookie,
Origin/CSRF, credenciales incorrectas genéricas, logout/caducidad, usuarios
deshabilitados, revocación, aislamiento entre usuarios, conflictos de revisión,
persistencia tras reinicio, rechazo de esquemas, capacidad retenida tras
cancelación y renderizado Fox con escape y controles por rol. No constituyen
atestación móvil física ni certificación de seguridad.
