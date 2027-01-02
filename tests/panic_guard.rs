//! A panicking handler must answer with a clean 500 instead of dropping the
//! connection or poisoning the server task.

use axum::routing::get;
use axum::Router;
use tower_http::catch_panic::CatchPanicLayer;

#[tokio::test]
async fn panics_become_500_responses() {
    let app = Router::new()
        .route("/boom", get(|| async { panic!("intentional test panic") }))
        .layer(CatchPanicLayer::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let response = reqwest::get(format!("http://{addr}/boom")).await.unwrap();
    assert_eq!(
        response.status(),
        reqwest::StatusCode::INTERNAL_SERVER_ERROR
    );
}

#[test]
fn production_router_keeps_catch_panic_layer_inside_security_headers() {
    let mod_rs = std::fs::read_to_string(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/routes/mod.rs"),
    )
    .expect("read src/routes/mod.rs");
    let catch_pos = mod_rs
        .find("CatchPanicLayer::new()")
        .expect("src/routes/mod.rs must install CatchPanicLayer::new() on the production router");
    let sec_pos = mod_rs
        .find("middleware::from_fn(security_headers)")
        .expect("src/routes/mod.rs must install security_headers middleware");
    assert!(
        catch_pos < sec_pos,
        "CatchPanicLayer must sit inside security_headers so 500 panic responses still carry security headers"
    );
}
