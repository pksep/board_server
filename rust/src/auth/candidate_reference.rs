//! auth/tests/access-token-candidates.spec.ts.
use super::*;
use axum::http::HeaderValue;

fn tokens(auth: Option<&str>, raw: Option<&str>, parsed: Option<&str>) -> ApiResult<Vec<String>> {
    let mut headers = HeaderMap::new();
    if let Some(auth) = auth {
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(auth).unwrap());
    }
    if let Some(raw) = raw {
        headers.insert(header::COOKIE, HeaderValue::from_str(raw).unwrap());
    }
    candidates(&headers, parsed)
}

#[test]
fn duplicate_cookies_decoded_once() {
    assert_eq!(
        tokens(
            None,
            Some("other=private; access_token=old; access_token=new%2Etoken; access_token=old"),
            Some("old")
        )
        .unwrap(),
        ["old", "new.token"]
    );
}
#[test]
fn bearer_overrides_cookies() {
    assert_eq!(
        tokens(Some("Bearer current"), Some("access_token=stale"), None).unwrap(),
        ["current"]
    );
}
macro_rules! malformed {
    ($name:ident,$value:literal) => {
        #[test]
        fn $name() {
            assert_eq!(
                tokens(Some($value), Some("access_token=valid"), None)
                    .unwrap_err()
                    .0,
                StatusCode::UNAUTHORIZED
            )
        }
    };
}
malformed!(basic_auth, "Basic credentials");
malformed!(missing_bearer_value, "Bearer");
malformed!(empty_authorization, "");
malformed!(two_bearer_values, "Bearer one two");

#[test]
fn fallback_only_without_raw_cookie() {
    assert_eq!(
        tokens(None, None, Some("unit-test")).unwrap(),
        ["unit-test"]
    );
    assert!(
        tokens(None, Some("other=value"), Some("discarded"))
            .unwrap()
            .is_empty()
    );
}
#[test]
fn bounds_token_count_and_size() {
    let raw = (0..9)
        .map(|i| format!("access_token={i}"))
        .collect::<Vec<_>>()
        .join("; ");
    assert_eq!(
        tokens(None, Some(&raw), None).unwrap_err().0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        tokens(Some(&format!("Bearer {}", "a".repeat(16385))), None, None)
            .unwrap_err()
            .0,
        StatusCode::UNAUTHORIZED
    );
}
