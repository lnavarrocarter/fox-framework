# Políticas de resiliencia

[Guía](index.md) | [English](../en/resilience.md)

La feature opcional `resilience` ofrece `fox_framework::resilience`: timeouts
por intento, reintentos con backoff exponencial y jitter completo, circuit
breakers y bulkheads para llamadas a otros servicios. Es H8-B
([#105](https://github.com/lnavarrocarter/fox-framework/issues/105)) y la base
común que usan los adaptadores de H9–H11, como exige el
[ADR de adaptadores](adapters.md).

La feature solo depende de `tokio` y `tracing`. No requiere la feature
`server`, así que clientes y tareas en segundo plano pueden usarla sin el
servidor HTTP.

```toml
fox-framework = { version = "2.0.0-alpha.1", default-features = false, features = ["resilience"] }
```

## Composición

`Resilience` combina las políticas de una dependencia. Cada intento pasa por el
circuit breaker, luego por el bulkhead y luego por el timeout. El bucle de
reintentos envuelve los intentos y nunca ocupa un cupo del bulkhead mientras
espera.

```rust,ignore
use fox_framework::resilience::*;
use std::time::Duration;

let breaker = CircuitBreaker::new("inventory", CircuitBreakerConfig::default())?;
let bulkhead = Bulkhead::new("inventory", BulkheadConfig {
    max_concurrent: 32,
    max_queue: 64,
    max_wait: Some(Duration::from_millis(200)),
})?;
let policy = Resilience::new("inventory")
    .timeout(Duration::from_secs(2))?
    .retry(Retry::new(RetryConfig::default())?)
    .circuit_breaker(breaker)
    .bulkhead(bulkhead);

let stock = policy.call_idempotent(|| client.get_stock(sku)).await?;
```

Clonar `Resilience` es barato. Los clones comparten el breaker y el bulkhead,
así que conviene crearlos una vez por dependencia y conservarlos mientras viva
el proceso.

## Los reintentos son explícitos

Repetir una operación que ya tuvo efecto, como un pago o un `INSERT`, es un
error. Por eso quien llama decide en cada llamada:

| Método | Reintenta |
| --- | --- |
| `call` | Nunca. Para operaciones no idempotentes. |
| `call_idempotent` | Cualquier error o timeout. Para lecturas y escrituras idempotentes. |
| `call_classified(clasificador, …)` | Solo los `Failure` que acepte el clasificador, por ejemplo errores que ocurren antes de enviar la petición. |

Un timeout cuenta como un fallo de efecto desconocido: `call` no lo reintenta y
un clasificador lo recibe como `Failure::Timeout`.

## Políticas

| Política | Configuración | Comportamiento |
| --- | --- | --- |
| Timeout | `Resilience::timeout(d)`, `d > 0` | Acota cada intento, no la llamada completa. |
| `Retry` | `RetryConfig`: `max_attempts` (1–100, por defecto 3), `initial_backoff` (100 ms), `max_backoff` (5 s), `multiplier` (2), `max_elapsed` (30 s), `seed` | La espera antes del reintento *n* es uniforme en `[0, min(max_backoff, initial × multiplier^(n-1))]` (jitter completo). Se detiene antes si la siguiente espera superaría `max_elapsed`. |
| `CircuitBreaker` | `CircuitBreakerConfig`: `trip` (`ConsecutiveFailures(n)` o `FailureRate { rate, window, minimum_calls }`, ventana ≤ 10.000), `cooldown` (30 s), `half_open_probes` (1) | Cerrado → abierto cuando se cumple la condición; abierto rechaza las llamadas sin ejecutarlas; tras `cooldown` se ejecutan hasta `half_open_probes` sondas; todas deben salir bien para cerrar, y cualquier fallo lo reabre. |
| `Bulkhead` | `BulkheadConfig`: `max_concurrent` (64), `max_queue` (0), `max_wait` | Limita los intentos simultáneos; hasta `max_queue` llamadas esperan como mucho `max_wait`; el resto se rechaza al momento. |

Toda duración (timeout, backoffs, `max_elapsed`, `cooldown`, `max_wait`) debe
ser mayor que cero y de como mucho un día (`MAX_DURATION`). Cada configuración
tiene un método `validate()`, y los constructores rechazan valores fuera de
estos límites con `PolicyConfigError`.

Cada fase half-open es una ronda distinta: una sonda lenta de una ronda
anterior que termina después no libera cupo ni cuenta para cerrar la ronda
actual. La condición por tasa compara `fallos / llamadas >= rate`, así que el
umbral exacto (por ejemplo 3 de 10 con `rate: 0.3`) abre el circuito.

## Errores

Las llamadas devuelven `ResilienceError<E>`:

- `Timeout`: el único intento superó el timeout.
- `CircuitOpen`: el breaker rechazó la llamada; la operación no se ejecutó.
- `BulkheadFull`: sin cupo ni lugar o tiempo para esperar; la operación no se ejecutó.
- `Inner(E)`: la operación falló y no se reintentó.
- `RetriesExhausted { attempts, last }`: hubo varios intentos; `last` es el
  fallo final. Un reintento que encuentra el circuito abierto se detiene ahí,
  con `last = CircuitOpen`.

## Observabilidad

Las políticas emiten eventos de `tracing` con nombres estables. Sus únicos
campos son el nombre estático de la política y números pequeños, nunca
argumentos ni errores de la llamada, así que sirven como etiquetas de métricas.

| Evento | Nivel | Campos |
| --- | --- | --- |
| `fox.resilience.retry` | debug | `policy`, `attempt`, `delay_ms` |
| `fox.resilience.timeout` | debug | `policy` |
| `fox.resilience.circuit_state` | info | `policy`, `from`, `to` |
| `fox.resilience.circuit_rejected` | debug | `policy` |
| `fox.resilience.bulkhead_full` | debug | `policy` |

`CircuitBreaker::snapshot()` devuelve el estado, los resultados de la ventana y
los totales de rechazos y aperturas; `Bulkhead::snapshot()` devuelve las
llamadas en curso y en espera y el total de rechazos. El exportador
OpenTelemetry de H8-C
([#106](https://github.com/lnavarrocarter/fox-framework/issues/106)) los
publicará como métricas.

## Límites

- El generador de jitter es SplitMix64 sembrado con la aleatoriedad de hash del
  proceso. No es criptográfico ni necesita serlo.
- El breaker cuenta todo error y timeout como fallo. Decidir qué errores no
  deben contar queda para los adaptadores.
- Las políticas no cancelan el trabajo ya enviado a un servicio remoto: un
  timeout solo deja de esperarlo.
