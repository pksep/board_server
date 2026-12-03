use super::*;
#[test]
fn internal_board_rejects_invalid_date() {
    let body = json!({"title":"План производства","startDate":"завтра"});
    assert!(matches!(
        CreateBoardInput::parse(&body),
        Err(ApiError(StatusCode::BAD_REQUEST, _))
    ));
}
#[test]
fn typed_board_preserves_valid_fields() {
    let body = json!({"title":"План производства","startDate":"2026-08-21"});
    let dto: CreateBoardInput<'_> = CreateBoardInput::parse(&body).unwrap();
    assert_eq!(dto.title, "План производства");
    assert_eq!(dto.start_date, Some("2026-08-21"));
}
