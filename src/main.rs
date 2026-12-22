mod config;
mod logging;

use std::process::ExitCode;

use axum::{Router, routing::get};

use config::Config;

#[tokio::main]
async fn main() -> ExitCode {
    let config = match Config::load(|name| std::env::var_os(name)) {
        Ok(config) => config,
        Err(invalid) => {
            logging::init(Config::default().log_level);
            for setting in invalid {
                tracing::error!(
                    variable = setting.name,
                    expected = setting.expected,
                    "invalid configuration"
                );
            }
            return ExitCode::FAILURE;
        }
    };

    logging::init(config.log_level);

    let address = config.http_address;
    let listener = match tokio::net::TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(%address, %error, "cannot open port");
            return ExitCode::FAILURE;
        }
    };

    tracing::info!(%address, "listening");

    if let Err(error) = axum::serve(listener, router()).await {
        tracing::error!(%error, "server stopped");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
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
