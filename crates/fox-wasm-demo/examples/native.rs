use fox_wasm_demo::DemoRenderer;
use std::{env, fs, io};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 3 {
        return Err(io::Error::other("usage: native <template.fox> <data.json>").into());
    }
    let renderer = DemoRenderer::new(&fs::read_to_string(&args[1])?).map_err(io::Error::other)?;
    let result = renderer.render(&fs::read_to_string(&args[2])?);
    println!("{result}");
    Ok(())
}
