//! Written by fox's tests/generate.rs: the generated adapters' readiness
//! checks are served at /readyz, and fail closed until `ping` is written.

use fox_framework::{Bytes, ServerConfig, StatusCode};
use http_body_util::BodyExt;

#[tokio::test]
async fn readiness_is_not_ready_until_the_adapters_answer() -> Result<(), Box<dyn std::error::Error>>
{
    let dispatcher = gen_app::app(ServerConfig::default())?.into_dispatcher();
    dispatcher.start().await?;
    let request = http::Request::builder().uri("/readyz").body(Bytes::new())?;
    let response = dispatcher
        .dispatch(request, ([127, 0, 0, 1], 0).into())
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = response.into_body().collect().await?.to_bytes();
    let body = String::from_utf8(body.to_vec())?;
    assert!(
        body.contains("billing") && body.contains("search"),
        "{body}"
    );
    let request = http::Request::builder()
        .uri("/healthz")
        .body(Bytes::new())?;
    let response = dispatcher
        .dispatch(request, ([127, 0, 0, 1], 0).into())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    dispatcher.shutdown().await?;
    Ok(())
}
