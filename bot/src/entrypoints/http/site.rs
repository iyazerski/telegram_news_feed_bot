use axum::Router;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::{IntoResponse, Redirect};
use axum::routing::get;

// The Mini App is built into the binary, so the image needs no files next to it.
const INDEX_HTML: &str = include_str!("static/index.html");
const APP_JS: &str = include_str!("static/app.js");
const STYLES_CSS: &str = include_str!("static/styles.css");

/// Return the routes that serve health checks and the Mini App page.
pub fn router() -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        // Relative asset paths in the page need the trailing slash.
        .route("/", get(|| async { Redirect::temporary("/app/") }))
        .route("/app", get(|| async { Redirect::temporary("/app/") }))
        .route("/app/", get(|| async { asset("text/html; charset=utf-8", INDEX_HTML) }))
        .route("/app/app.js", get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }))
        .route("/app/styles.css", get(|| async { asset("text/css; charset=utf-8", STYLES_CSS) }))
}

/// Answer with a built-in Mini App file, which browsers check again on each load so a deploy shows up at once.
fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    ([(CONTENT_TYPE, content_type), (CACHE_CONTROL, "no-cache")], body)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn the_site_serves_health_checks_and_the_mini_app() {
        let site = router();
        let get = |uri: &str| Request::get(uri).body(Body::empty()).unwrap();
        let status = async |uri: &str| site.clone().oneshot(get(uri)).await.unwrap().status();

        let page = site.clone().oneshot(get("/app/")).await.unwrap();
        let redirect = site.clone().oneshot(get("/")).await.unwrap();

        assert_eq!(status("/healthz").await, StatusCode::OK);
        assert_eq!(page.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(redirect.headers()["location"], "/app/");
        assert_eq!(status("/app/app.js").await, StatusCode::OK);
        assert_eq!(status("/app/missing.js").await, StatusCode::NOT_FOUND);
    }
}
