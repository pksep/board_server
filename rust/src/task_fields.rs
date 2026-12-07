use crate::{
    http::{ApiError, ApiResult},
    time::parse_date,
};
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

#[cfg(test)]
mod member_reference;

pub const INVALID: ApiError = ApiError(StatusCode::BAD_REQUEST, "Некорректные поля задачи");
pub const DENIED: ApiError = ApiError(
    StatusCode::FORBIDDEN,
    "Ваша роль не может выполнить это действие с задачей",
);
pub const MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "Задача не найдена");
pub const FIELDS: &[&str] = &[
    "controllerIds",
    "responsibleIds",
    "timeNormMinutes",
    "title",
    "linkedEntity",
    "description",
    "priority",
    "approvalStatus",
    "dueDate",
    "startDate",
    "customAttributeValues",
    "columnId",
    "parentTaskId",
    "assigneeIds",
    "tagIds",
    "order",
];

pub fn id(v: &Value) -> ApiResult<i32> {
    v.as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .filter(|&i| i > 0)
        .ok_or(INVALID)
}
pub fn ids(v: &Value) -> ApiResult<Vec<i32>> {
    let rows = v.as_array().ok_or(INVALID)?;
    let values = rows.iter().map(id).collect::<ApiResult<BTreeSet<_>>>()?;
    if values.len() != rows.len() || values.len() > 500 {
        return Err(INVALID);
    }
    Ok(values.into_iter().collect())
}
pub(crate) async fn active_members(
    db: &mut PgConnection,
    project: i32,
    selected: Option<&[i32]>,
) -> ApiResult<Vec<i32>> {
    Ok(sqlx::query_scalar("SELECT m.user_id FROM project_members m JOIN users u ON u.id=m.user_id AND u.ban=false WHERE m.project_id=$1 AND ($2::int[] IS NULL OR m.user_id=ANY($2)) ORDER BY m.user_id FOR SHARE OF m,u").bind(project).bind(selected).fetch_all(db).await?)
}

pub async fn members(db: &mut PgConnection, project: i32, values: &[i32]) -> ApiResult<()> {
    if values.is_empty() {
        return Ok(());
    }
    let rows = active_members(db, project, Some(values)).await?;
    if values.iter().any(|n| !rows.contains(n)) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Исполнителями могут быть только активные участники проекта",
        ));
    }
    Ok(())
}

pub fn includes(v: &Value, id: i32) -> bool {
    v.as_array().is_some_and(|a| a.iter().any(|i| i == id))
}
pub fn roles(task: &Value, user: i32) -> Vec<&'static str> {
    let mut roles = vec![];
    for (role, key) in [
        ("controller", "controllerIds"),
        ("responsible", "responsibleIds"),
        ("assignee", "assigneeIds"),
    ] {
        if includes(&task[key], user)
            || (role == "controller" && task[key].is_null() && task["createdById"] == user)
        {
            roles.push(role)
        }
    }
    if roles.is_empty() {
        roles.push("otherMember")
    }
    roles
}
pub fn scope(permission: &Value, board: i32) -> &Value {
    permission["boards"]
        .as_array()
        .and_then(|a| a.iter().find(|v| v["boardId"] == board))
        .unwrap_or(permission)
}
pub fn allow_create(rules: &Value, col: i32, user: i32) -> bool {
    if !rules["createUserIds"].is_null() {
        return includes(&rules["createUserIds"], user);
    }
    rules["createRules"].as_array().is_none_or(|rules| {
        rules
            .iter()
            .any(|r| includes(&r["userIds"], user) && includes(&r["columnIds"], col))
    })
}
pub fn allow_edit(body: &Value, task: &Value, rules: &Value, user: i32) -> ApiResult<()> {
    let roles = roles(task, user);
    let mut attributes = vec![];
    for key in body.as_object().ok_or(INVALID)?.keys() {
        match key.as_str() {
            "description" => (),
            "title" | "assigneeIds" | "controllerIds" | "responsibleIds" => {
                if !(roles.contains(&"controller")
                    || key == "assigneeIds" && roles.contains(&"responsible"))
                {
                    return Err(DENIED);
                }
            }
            _ => attributes.push(key.as_str()),
        }
    }
    if !attributes.is_empty()
        && !roles
            .iter()
            .any(|r| rules[*r]["canEditAttributes"] != false)
        && !(roles.contains(&"assignee") && attributes.iter().all(|&key| key == "startDate"))
    {
        return Err(DENIED);
    }
    Ok(())
}

async fn custom(
    db: &mut PgConnection,
    project: i32,
    defs: &Value,
    values: &Value,
) -> ApiResult<Value> {
    let mut result = json!({});
    let mut people = BTreeSet::new();
    for (k, v) in values.as_object().ok_or(INVALID)? {
        let def = defs
            .as_array()
            .and_then(|a| a.iter().find(|d| d["id"] == *k))
            .ok_or(INVALID)?;
        result[k] = if v.is_null() || v == "" {
            Value::Null
        } else {
            match def["type"].as_str() {
                Some("boolean") if v.is_boolean() => v.clone(),
                Some("number") if v.is_number() => v.clone(),
                Some("text") if v.as_str().is_some_and(|s| s.chars().count() <= 5000) => v.clone(),
                Some("date") => json!(
                    v.as_str()
                        .and_then(parse_date)
                        .ok_or(INVALID)?
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                ),
                Some("participants") => {
                    let mut list = vec![];
                    for val in v.as_array().ok_or(INVALID)? {
                        let n = val
                            .as_str()
                            .and_then(|s| s.parse::<i32>().ok())
                            .filter(|i| *i > 0)
                            .or_else(|| id(val).ok())
                            .ok_or(INVALID)?;
                        if !list.contains(&n) {
                            list.push(n);
                            people.insert(n);
                        }
                    }
                    json!(list)
                }
                _ => return Err(INVALID),
            }
        };
    }
    members(db, project, &people.into_iter().collect::<Vec<_>>()).await?;
    Ok(result)
}

pub async fn apply(
    db: &mut PgConnection,
    project: i32,
    defs: &Value,
    state: &mut Value,
    body: &Value,
) -> ApiResult<()> {
    if body.get("customAttributeValues").is_some() && body.get("customAttributeChanges").is_some() {
        return Err(INVALID);
    }
    for (k, v) in body.as_object().ok_or(INVALID)? {
        let val = match k.as_str() {
            "title" => {
                crate::validation::title(body, false, true)?;
                v.clone()
            }
            "description" if v.as_str().is_some_and(|s| s.chars().count() <= 200000) => v.clone(),
            "priority" if matches!(v.as_str(), Some("" | "low" | "medium" | "high" | "urgent")) => {
                v.clone()
            }
            "approvalStatus" if matches!(v.as_str(), Some("" | "yes" | "no")) => v.clone(),
            "timeNormMinutes" if v.is_null() || id(v).is_ok() => v.clone(),
            "linkedEntity"
                if v.is_null()
                    || (matches!(v["type"].as_str(), Some("product" | "cbed" | "detal"))
                        && id(&v["id"]).is_ok()
                        && v["name"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.chars().count() <= 512)
                        && v["designation"]
                            .as_str()
                            .is_some_and(|s| s.chars().count() <= 512)) =>
            {
                v.clone()
            }
            "dueDate" if v.is_null() => Value::Null,
            "startDate" | "dueDate" => json!(
                v.as_str()
                    .and_then(parse_date)
                    .ok_or(INVALID)?
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            ),
            "assigneeIds" | "responsibleIds" | "controllerIds" => {
                let selected = ids(v)?;
                if k == "controllerIds" && selected.is_empty() {
                    return Err(INVALID);
                }
                members(db, project, &selected).await?;
                json!(selected)
            }
            "tagIds" => {
                let selected = ids(v)?;
                let found:Vec<i32>=sqlx::query_scalar(r#"SELECT id FROM project_tags WHERE project_id=$1 AND id=ANY($2) AND "deletedAt" IS NULL FOR SHARE"#)
                    .bind(project).bind(&selected).fetch_all(&mut *db).await?;
                if found.len() != selected.len() {
                    return Err(INVALID);
                }
                json!(selected)
            }
            "parentTaskId" => crate::validation::parent_task(v)?.clone(),
            "customAttributeValues" => custom(db, project, defs, v).await?,
            "customAttributeChanges" => {
                let mut merged = state["customAttributeValues"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                merged.extend(v.as_object().ok_or(INVALID)?.clone());
                state["customAttributeValues"] =
                    custom(db, project, defs, &Value::Object(merged)).await?;
                continue;
            }
            _ => return Err(INVALID),
        };
        state[k] = val;
    }
    if body.get("dueDate").is_some() {
        validate_date_order(state)?;
    }
    Ok(())
}

pub fn validate_date_order(state: &Value) -> ApiResult<()> {
    if state["dueDate"]
        .as_str()
        .zip(state["startDate"].as_str())
        .is_some_and(|(d, s)| parse_date(d) < parse_date(s))
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Требуемое время готовности не может быть раньше даты начала работ",
        ));
    }
    Ok(())
}
pub fn update_changes(before: &Value, after: &Value) -> Value {
    static EMPTY_EDITOR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)&(?:nbsp|#160|#xA0);|<br\s*/?>|</?(?:p|div)(?:\s[^>]*)?>").unwrap()
    });
    let normalize = |row: &Value| {
        let mut row = row.clone();
        let text = row["description"].as_str().unwrap_or("").trim();
        row["description"] = json!(if EMPTY_EDITOR.replace_all(text, "").trim().is_empty() {
            ""
        } else {
            text
        });
        row
    };
    changes(
        &normalize(before),
        &normalize(after),
        &[
            "linkedEntity",
            "title",
            "description",
            "priority",
            "dueDate",
            "startDate",
            "customAttributeValues",
            "approvalStatus",
            "parentTaskId",
            "columnId",
            "order",
            "assigneeIds",
            "controllerIds",
            "responsibleIds",
            "timeNormMinutes",
            "tagIds",
        ],
    )
}
pub fn changes(before: &Value, after: &Value, fields: &[&str]) -> Value {
    Value::Array(
        fields
            .iter()
            .filter_map(|&key| {
                let a = &before[key];
                let b = &after[key];
                (a != b).then(|| json!({"field":key,"before":a,"after":b}))
            })
            .collect(),
    )
}

#[cfg(test)]
mod role_tests {
    use super::*;

    #[test]
    fn legacy_creator_is_controller_until_an_explicit_list_is_set() {
        let mut task = json!({"createdById":7});
        assert_eq!(roles(&task, 7), vec!["controller"]);
        task["controllerIds"] = json!([]);
        assert_eq!(roles(&task, 7), vec!["otherMember"]);
    }

    #[test]
    fn an_explicit_board_rule_applies_only_to_that_board() {
        let rules = json!({"otherMember":{"canEditAttributes":false},"boards":[{"boardId":8,"otherMember":{"canEditAttributes":true}}]});
        let patch = json!({"timeNormMinutes":30});
        let task = json!({"createdById":2});
        assert!(allow_edit(&patch, &task, scope(&rules, 8), 7).is_ok());
        assert!(allow_edit(&patch, &task, scope(&rules, 9), 7).is_err());
    }

    #[test]
    fn assignee_may_change_only_the_start_date_under_attribute_restriction() {
        let rules = json!({"assignee":{"canEditAttributes":false}});
        let task = json!({"assigneeIds":[7]});
        assert!(allow_edit(&json!({"startDate":null}), &task, &rules, 7).is_ok());
        assert!(
            allow_edit(
                &json!({"startDate":null,"priority":"high"}),
                &task,
                &rules,
                7
            )
            .is_err()
        );
    }

    #[test]
    fn either_of_two_roles_can_grant_attribute_editing() {
        let rules = json!({"assignee":{"canEditAttributes":false},"responsible":{"canEditAttributes":true}});
        let task = json!({"assigneeIds":[7],"responsibleIds":[7]});
        assert!(allow_edit(&json!({"priority":"urgent"}), &task, &rules, 7).is_ok());
    }

    #[test]
    fn empty_creation_rules_and_absent_rules_have_distinct_meanings() {
        assert!(allow_create(&json!({}), 42, 7));
        assert!(!allow_create(&json!({"createRules":[]}), 42, 7));
        let rules = json!({"createRules":[{"userIds":[7],"columnIds":[42]}]});
        assert!(allow_create(&rules, 42, 7));
        assert!(!allow_create(&rules, 43, 7));
        assert!(!allow_create(&rules, 42, 8));
    }
}
