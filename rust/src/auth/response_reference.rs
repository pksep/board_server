use super::*;

/// The legacy transport double can supply a final 199 response even though HTTP servers cannot.
#[tokio::test]
async fn informational_status_with_valid_body() {
    let body = json!({"ok":true,"user":{"id":42,"tabel":"0042"}});
    let response = axum::http::Response::builder()
        .status(199)
        .body(reqwest::Body::from(body.to_string()))
        .unwrap();
    assert_eq!(
        Auth::verified_response(response.into(), false)
            .await
            .unwrap_err()
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}
