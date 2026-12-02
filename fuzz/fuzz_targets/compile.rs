#![no_main]

use fox_engine_fuzz::{MAX_INPUT, check_diagnostic, data, engine, exercise};
use fox_framework::template::{Engine, RenderOptions};
use libfuzzer_sys::fuzz_target;
use serde_json::json;
use std::sync::{Arc, LazyLock};

static ENGINE: LazyLock<Arc<Engine>> = LazyLock::new(engine);

fuzz_target!(|bytes: &[u8]| {
    if bytes.len() > MAX_INPUT {
        return;
    }
    let Ok(source) = std::str::from_utf8(bytes) else {
        return;
    };
    match ENGINE.compile(source) {
        Ok(template) => exercise(
            &template,
            source,
            &data(),
            &json!({}),
            RenderOptions::default(),
        ),
        Err(error) => check_diagnostic(&error, source),
    }
});
