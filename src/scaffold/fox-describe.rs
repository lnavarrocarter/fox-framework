fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = __CRATE__::app(fox_framework::ServerConfig::default())?;
    println!("{}", fox_framework::inspect::describe_json(&app));
    Ok(())
}
