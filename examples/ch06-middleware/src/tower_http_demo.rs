//! 6.2 tower-http 全家桶演示：
//! `CorsLayer`、`CompressionLayer`、`SetRequestIdLayer` /
//! `PropagateRequestIdLayer`、`TimeoutLayer`、`CatchPanicLayer`。
//! `TraceLayer` 挂在整个应用的全局层，见 `lib.rs` 的 `app()`。

use std::time::Duration;

use axum::{
    Json, Router,
    http::{HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use tower_http::{
    catch_panic::CatchPanicLayer,
    compression::CompressionLayer,
    cors::{AllowOrigin, CorsLayer},
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    timeout::TimeoutLayer,
};

use crate::error::ApiResponse;

/// 请求 ID 的头名：生成与回传都用它。
const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

// ANCHOR: tower_http_demo
/// 6.2 演示路由：每个路由挂一个 tower-http 中间件。
pub fn tower_http_demo() -> Router {
    Router::new()
        // CORS：只允许 https://example.com 跨域访问
        .route("/cors", get(cors_handler).layer(cors_layer()))
        // 压缩：响应体超过 32 字节时按 Accept-Encoding 压缩（此处启用 gzip）
        .route(
            "/compressed",
            get(compressed_handler).layer(CompressionLayer::new()),
        )
        // 请求 ID：Set 在外层负责生成，Propagate 在内层负责回传到响应头
        // （用 route_layer 保持错误类型不变，见书稿 6.5）
        .route(
            "/rid",
            get(rid_handler)
                .route_layer(PropagateRequestIdLayer::new(X_REQUEST_ID))
                .route_layer(SetRequestIdLayer::new(X_REQUEST_ID, MakeRequestUuid)),
        )
        // 超时：处理超过 100ms 直接返回 408
        .route(
            "/slow",
            get(slow_handler).layer(TimeoutLayer::with_status_code(
                StatusCode::REQUEST_TIMEOUT,
                Duration::from_millis(100),
            )),
        )
        // panic 兜底：handler panic 被转成 500 响应而不是拖垮整个服务
        .route("/panic", get(panic_handler).layer(CatchPanicLayer::new()))
}
// ANCHOR_END: tower_http_demo

// ANCHOR: cors_layer
fn cors_layer() -> CorsLayer {
    // 用 list 变体：只有列表里的 Origin 才会收到 CORS 响应头。
    // （若传单个 HeaderValue，tower-http 会当成"常量"，对所有请求原样返回该值，
    // 不做来源校验，见书稿 6.7 常见坑。）
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(["https://example.com"
            .parse::<HeaderValue>()
            .unwrap()]))
        .allow_methods([Method::GET, Method::POST])
        .allow_headers([header::CONTENT_TYPE])
}
// ANCHOR_END: cors_layer

// ANCHOR: handlers
#[derive(Debug, Serialize)]
struct EchoData {
    message: String,
}

async fn cors_handler() -> Json<ApiResponse<EchoData>> {
    Json(ApiResponse::ok(EchoData {
        message: "cors ok".to_owned(),
    }))
}

async fn rid_handler() -> Json<ApiResponse<EchoData>> {
    Json(ApiResponse::ok(EchoData {
        message: "request id propagated".to_owned(),
    }))
}

async fn compressed_handler() -> Json<ApiResponse<EchoData>> {
    // 重复足够多次，让响应体远超 32 字节的默认压缩阈值。
    let big = "Axum 压缩示例：同一句话重复很多遍，让响应体超过压缩阈值。".repeat(40);
    Json(ApiResponse::ok(EchoData { message: big }))
}

async fn slow_handler() -> Response {
    // 睡眠 200ms：超过路由上 100ms 的 TimeoutLayer 预算。
    tokio::time::sleep(Duration::from_millis(200)).await;
    Json(ApiResponse::ok(EchoData {
        message: "slow but done".to_owned(),
    }))
    .into_response()
}

async fn panic_handler() -> Json<ApiResponse<EchoData>> {
    panic!("boom: deliberate panic for CatchPanicLayer demo");
}
// ANCHOR_END: handlers

#[cfg(test)]
mod tests {
    use std::io::Read;

    use axum::http::{Method, StatusCode, header};
    use flate2::read::GzDecoder;

    use crate::test_util::send;

    use super::*;

    #[tokio::test]
    async fn cors_allows_listed_origin() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::ORIGIN, "https://example.com".parse().unwrap());

        let (status, resp_headers, _) =
            send(tower_http_demo(), Method::GET, "/cors", headers, "").await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            resp_headers[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            "https://example.com"
        );
    }

    #[tokio::test]
    async fn cors_ignores_unknown_origin() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::ORIGIN, "https://evil.example".parse().unwrap());

        let (_, resp_headers, _) = send(tower_http_demo(), Method::GET, "/cors", headers, "").await;

        assert!(!resp_headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    }

    #[tokio::test]
    async fn cors_answers_preflight() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::ORIGIN, "https://example.com".parse().unwrap());
        headers.insert(
            header::ACCESS_CONTROL_REQUEST_METHOD,
            "GET".parse().unwrap(),
        );

        let (status, resp_headers, _) =
            send(tower_http_demo(), Method::OPTIONS, "/cors", headers, "").await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            resp_headers[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            "https://example.com"
        );
        assert!(
            resp_headers[header::ACCESS_CONTROL_ALLOW_METHODS]
                .to_str()
                .unwrap()
                .contains("GET")
        );
    }

    #[tokio::test]
    async fn compression_gzips_when_asked() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, "gzip".parse().unwrap());

        let (status, resp_headers, body) =
            send(tower_http_demo(), Method::GET, "/compressed", headers, "").await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(resp_headers[header::CONTENT_ENCODING], "gzip");

        let mut decoded = String::new();
        GzDecoder::new(&body[..])
            .read_to_string(&mut decoded)
            .expect("body is valid gzip");
        assert!(decoded.contains("Axum 压缩示例"));
    }

    #[tokio::test]
    async fn compression_skips_without_accept_encoding() {
        let (_, resp_headers, body) = send(
            tower_http_demo(),
            Method::GET,
            "/compressed",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;

        assert!(!resp_headers.contains_key(header::CONTENT_ENCODING));
        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("Axum 压缩示例"));
    }

    #[tokio::test]
    async fn request_id_is_generated_and_propagated() {
        let (status, resp_headers, _) = send(
            tower_http_demo(),
            Method::GET,
            "/rid",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        let id = resp_headers.get("x-request-id").expect("id header present");
        assert!(!id.is_empty());
    }

    #[tokio::test]
    async fn request_id_keeps_client_supplied_value() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-request-id", "client-supplied-id".parse().unwrap());

        let (_, resp_headers, _) = send(tower_http_demo(), Method::GET, "/rid", headers, "").await;

        assert_eq!(resp_headers["x-request-id"], "client-supplied-id");
    }

    #[tokio::test]
    async fn slow_route_times_out_with_408() {
        let (status, _, _) = send(
            tower_http_demo(),
            Method::GET,
            "/slow",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;

        assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
    }

    #[tokio::test]
    async fn panic_turns_into_500() {
        let (status, _, _) = send(
            tower_http_demo(),
            Method::GET,
            "/panic",
            axum::http::HeaderMap::new(),
            "",
        )
        .await;

        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }
}
