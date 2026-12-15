# Salud: liveness y readiness

[Guía](index.md) | [English](../en/health.md)

La feature opt-in `health` implementa
[#104](https://github.com/lnavarrocarter/fox-framework/issues/104) (H8-A).
No añade dependencias externas ni registra endpoints automáticamente.

```rust,ignore
use fox_framework::health::{self, HealthConfig};
use std::time::Duration;

let app = app
    .health_check(health::from_fn("db", || async { Ok(()) }))?
    .health_check(health::from_fn("search", || async { Ok(()) }).optional())?
    .health_endpoints(HealthConfig {
        shutdown_grace: Duration::from_secs(5),
        ..HealthConfig::default()
    })?;
```

```sh
cargo test --locked --features health --test health
```

## Endpoints

| Ruta (por defecto) | Responde | Ejecuta checks |
| --- | --- | --- |
| `/healthz` | `200 {"status":"pass"}` mientras el proceso sirve peticiones | No |
| `/readyz` | `200` con `pass`/`degraded`, `503` con `fail` | Sí |

Ambas rutas son configurables, aceptan `HEAD` y envían `Cache-Control: no-store`.
La respuesta de readiness solo contiene el estado agregado y `pass`/`fail` por
nombre de check, por ejemplo
`{"status":"degraded","checks":{"db":"pass","search":"fail"}}`.
Los errores de cada check se registran con `tracing` y nunca se envían al
cliente.

## Checks

`HealthCheck` es el trait que implementan los adaptadores (H9–H11) y que
cualquier app puede implementar. `health::from_fn` envuelve un closure async.

- **Nombre:** de 1 a 64 bytes en minúsculas ASCII, dígitos, `-`, `_` o `.`;
  único por app. Como máximo 64 checks.
- **Obligatorio u opcional:** un check obligatorio que falla deja la app en
  `fail` (503). Uno opcional (`.optional()`) solo la deja en `degraded` (200).
- **Plazo:** 2 s por defecto (`.with_timeout(...)`), limitado además por
  `HealthConfig::total_timeout` (5 s por defecto). Un check que se pasa del
  plazo, devuelve error o entra en pánico cuenta como `fail`.

Los checks se ejecutan en paralelo. Cada evaluación se guarda durante
`cache_ttl` (1 s por defecto, 0 lo desactiva, máximo 60 s) y las sondas
simultáneas esperan a una única evaluación, así que las sondas no multiplican
la carga sobre las dependencias.

## Apagado ordenado

Cuando se pide el apagado, readiness responde `503 {"status":"fail","draining":true}`
sin consultar la caché. Con `shutdown_grace` mayor que cero (máximo 300 s) el
servidor sigue aceptando conexiones durante ese tiempo para que el balanceador
deje de enviar tráfico, y después cierra el listener y drena las conexiones
con `ServerConfig::shutdown_timeout`. Liveness sigue en `200` durante todo el
proceso.

El apagado se pide cuando se resuelve el future pasado a
`Server::serve_until`. `fox_framework::shutdown_signal()` se resuelve con
`SIGTERM` (Docker, Kubernetes, systemd) o `SIGINT`; ver
[despliegue](deploy.md).

## Límites

Los checks son código de la aplicación: un check que ignora la cancelación
puede seguir consumiendo recursos tras su plazo, aunque su resultado ya cuente
como `fail`. Readiness no es autenticación; exponer estas rutas solo a la red
de orquestación si los nombres de los checks son sensibles.
