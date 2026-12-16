use fox_framework::ServerConfig;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = match std::env::var("RUST_LOG") {
        Ok(value) => tracing_subscriber::EnvFilter::try_new(value)?,
        Err(std::env::VarError::NotPresent) => tracing_subscriber::EnvFilter::new("info"),
        Err(error) => return Err(error.into()),
    };
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let address = match std::env::var("FOX_ADDR") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => "127.0.0.1:3000".into(),
        Err(error) => return Err(error.into()),
    };
    let config = ServerConfig {
        listen_addr: address.parse()?,
        ..ServerConfig::default()
    };
    let server = __CRATE__::app(config)?.bind().await?;
    tracing::info!(address = %server.local_addr()?, "Fox is ready");
    // Stops on SIGTERM (Docker, Kubernetes, systemd) or Ctrl-C, draining
    // connections first.
    server.serve_until(fox_framework::shutdown_signal()).await?;
    Ok(())
}
