#![no_main]

use fox_engine_fuzz::{MAX_INPUT, SOURCE, engine, exercise, limits};
use fox_framework::template::{CompiledTemplate, RenderOptions};
use libfuzzer_sys::fuzz_target;
use serde_json::{Value, json};
use std::sync::LazyLock;

static TEMPLATE: LazyLock<CompiledTemplate> = LazyLock::new(|| engine().compile(SOURCE).unwrap());

fuzz_target!(|bytes: &[u8]| {
    if bytes.len() > MAX_INPUT {
        return;
    }
    let Ok(envelope) = serde_json::from_slice::<Value>(bytes) else {
        return;
    };
    let (Some(data), Some(bindings), Some(mode)) = (
        envelope.get("data"),
        envelope.get("bindings"),
        envelope.get("mode").and_then(Value::as_u64),
    ) else {
        return;
    };
    let mut ceiling = limits();
    let mut options = RenderOptions::default();
    match mode % 6 {
        0 => {}
        1 => ceiling.input_bytes = 32,
        2 => ceiling.output_bytes = 32,
        3 => ceiling.work = 64,
        4 => ceiling.depth = 4,
        5 => options.cancellation.cancel(),
        _ => unreachable!(),
    }
    options.limits = Some(ceiling);
    TEMPLATE
        .render(&fox_engine_fuzz::data(), &json!({}))
        .unwrap();
    exercise(&TEMPLATE, SOURCE, data, bindings, options);
});
