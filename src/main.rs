mod config;

use std::process::ExitCode;

use axum::{Router, routing::get};

use config::Config;

#[tokio::main]
async fn main() -> std::io::Result<ExitCode> {
    let config = match Config::load(|name| std::env::var_os(name)) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}");
            return Ok(ExitCode::FAILURE);
        }
    };

    let listener = tokio::net::TcpListener::bind(config.http_address).await?;
    axum::serve(listener, router()).await?;
    Ok(ExitCode::SUCCESS)
}

fn router() -> Router {
    Router::new().route("/", get(greet))
}

async fn greet() -> &'static str {
    "Hello, world!"
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
    };
    use tower::ServiceExt;

    use super::router;

    #[tokio::test]
    async fn get_root_returns_plain_text_greeting() {
        let request = Request::get("/").body(Body::empty()).unwrap();

        let response = router().oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"Hello, world!");
    }
}
