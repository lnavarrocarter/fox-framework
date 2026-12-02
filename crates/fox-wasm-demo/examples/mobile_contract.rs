//! Native reference for the public fixed-schema mobile acceptance fixture.

use fox_wasm_demo::DemoRenderer;
use std::{env, fs, io};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = env::args()
        .nth(1)
        .ok_or_else(|| io::Error::other("usage: mobile_contract <template.fox>"))?;
    let renderer = DemoRenderer::new(&fs::read_to_string(path)?).map_err(io::Error::other)?;
    println!("{}", renderer.contract());
    Ok(())
}
