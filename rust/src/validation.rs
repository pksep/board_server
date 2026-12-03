use crate::http::ApiError;
use axum::http::StatusCode;
use serde_json::Value;
use std::collections::HashSet;

#[derive(Debug, PartialEq, Eq)]
pub struct Violation {
    pub field: &'static str,
    pub constraint: &'static str,
    pub message: &'static str,
}

impl From<Violation> for ApiError {
    fn from(v: Violation) -> Self {
        Self(StatusCode::BAD_REQUEST, v.message)
    }
}

pub fn title<'a>(
    body: &'a Value,
    required: bool,
    task: bool,
) -> Result<Option<&'a str>, Violation> {
    let Some(value) = body.get("title") else {
        if required {
            return Err(Violation {
                field: "title",
                constraint: "isNotEmpty",
                message: if task {
                    "Название задачи обязательно"
                } else {
                    "Название доски обязательно"
                },
            });
        }
        return Ok(None);
    };
    let title = value.as_str().filter(|s| !s.is_empty()).ok_or(Violation {
        field: "title",
        constraint: "isNotEmpty",
        message: if task {
            "Название задачи обязательно"
        } else {
            "Название доски обязательно"
        },
    })?;
    if title.chars().count() > 255 {
        return Err(Violation {
            field: "title",
            constraint: "maxLength",
            message: if task {
                "Название задачи не должно превышать 255 символов"
            } else {
                "Название доски не должно превышать 255 символов"
            },
        });
    }
    Ok(Some(title))
}

pub fn board_members(value: Option<&Value>) -> Result<Option<Vec<i32>>, Violation> {
    let field = "membersIds";
    let Some(value) = value else { return Ok(None) };
    let error = |constraint| Violation {
        field,
        constraint,
        message: "Некорректные участники доски",
    };
    let values = value.as_array().ok_or_else(|| error("isArray"))?;
    let mut members = Vec::with_capacity(values.len());
    let mut unique = HashSet::new();
    for id in values {
        let id = id
            .as_i64()
            .and_then(|id| i32::try_from(id).ok())
            .ok_or_else(|| error("isInt"))?;
        if id <= 0 {
            return Err(error("isPositive"));
        }
        if !unique.insert(id) {
            return Err(error("arrayUnique"));
        }
        members.push(id);
    }
    Ok(Some(members))
}

pub fn parent_task(value: &Value) -> Result<&Value, Violation> {
    if value.is_null() {
        return Ok(value);
    }
    let n = value
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .ok_or(Violation {
            field: "parentTaskId",
            constraint: "isInt",
            message: "parentTaskId должен быть целым числом или null",
        })?;
    if n < 1 {
        return Err(Violation {
            field: "parentTaskId",
            constraint: "min",
            message: "parentTaskId должен быть положительным числом",
        });
    }
    Ok(value)
}

#[cfg(test)]
#[path = "validation_reference.rs"]
mod reference;
