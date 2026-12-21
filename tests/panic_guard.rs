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
