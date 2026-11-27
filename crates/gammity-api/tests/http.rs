//! HTTP-level tests of the router (no sockets, via `tower::ServiceExt::oneshot`).

#![allow(clippy::unwrap_used)]
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    response::Response,
};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn get(app: &Router, uri: &str, if_none_match: Option<&str>) -> Response {
    let mut req = Request::builder().uri(uri);
    if let Some(etag) = if_none_match {
        req = req.header(header::IF_NONE_MATCH, etag);
    }
    app.clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn body_string(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn health_returns_ok_json() {
    let app = gammity_api::router();
    let res = get(&app, "/api/v1/health", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_string(res).await, r#"{"ok":true}"#);
}

#[tokio::test]
async fn listener_roles_limit_what_is_served() {
    use gammity_api::Roles;
    let play_only = gammity_api::router_with_roles(
        Roles {
            api: false,
            ui: false,
            play: true,
        },
        None,
    );
    assert_eq!(
        get(&play_only, "/api/v1/health", None).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&play_only, "/", None).await.status(),
        StatusCode::NOT_FOUND
    );
    let api_only = gammity_api::router_with_roles(
        Roles {
            api: true,
            ui: false,
            play: false,
        },
        None,
    );
    assert_eq!(
        get(&api_only, "/api/v1/health", None).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        get(&api_only, "/", None).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn unknown_api_paths_are_json_404() {
    let app = gammity_api::router();
    for uri in ["/api/v1/nope", "/api/other", "/api"] {
        let res = get(&app, uri, None).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{uri}");
        let content_type = res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(
            content_type.starts_with("application/json"),
            "{uri}: {content_type}"
        );
    }
}

#[tokio::test]
async fn unknown_paths_fall_back_to_index_html() {
    let app = gammity_api::router();
    let index = get(&app, "/", None).await;
    assert_eq!(index.status(), StatusCode::OK);
    assert_eq!(index.headers()[header::CACHE_CONTROL], "no-cache");
    let index_body = body_string(index).await;
    assert!(index_body.contains("gammity"));

    let res = get(&app, "/some/unknown/page", None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_string(res).await, index_body);
}

#[tokio::test]
async fn if_none_match_gives_304() {
    let app = gammity_api::router();
    let first = get(&app, "/", None).await;
    let etag = first.headers()[header::ETAG].to_str().unwrap().to_owned();

    let second = get(&app, "/", Some(&etag)).await;
    assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(second.headers()[header::ETAG].to_str().unwrap(), etag);
    assert!(body_string(second).await.is_empty());

    let stale = get(&app, "/", Some("\"stale\"")).await;
    assert_eq!(stale.status(), StatusCode::OK);
}

#[tokio::test]
async fn hashed_assets_are_immutable_when_ui_is_built() {
    let app = gammity_api::router();
    let index = body_string(get(&app, "/", None).await).await;
    // Only meaningful with a real UI build; the placeholder page references no assets.
    let Some(start) = index.find("/assets/") else {
        return;
    };
    let rest = &index[start..];
    let end = rest.find('"').unwrap();
    let res = get(&app, &rest[..end], None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );
    assert!(res.headers().contains_key(header::ETAG));
}

#[tokio::test]
async fn missing_asset_is_404_not_spa() {
    let app = gammity_api::router();
    let res = get(&app, "/assets/missing-deadbeef.js", None).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}
