use crate::filters::{Filters, INVALID};
use chrono::{DateTime, Utc};

#[derive(Default, Debug)]
pub struct ColumnQuery<'a> {
    pub archived: bool,
    pub children: bool,
    pub flat_subtasks: bool,
    pub search: &'a str,
    pub limit: Option<i32>,
    pub offset: i32,
    pub assignee_ids: Vec<i32>,
    pub creator_ids: Vec<i32>,
    pub tag_ids: Vec<i32>,
    pub priorities: Vec<String>,
    pub start_from: Option<DateTime<Utc>>,
    pub start_to: Option<DateTime<Utc>>,
    pub due_from: Option<DateTime<Utc>>,
    pub due_to: Option<DateTime<Utc>>,
}

impl<'a> ColumnQuery<'a> {
    pub fn parse(f: &'a Filters) -> Result<Self, Vec<&'static str>> {
        let mut errors = vec![];
        macro_rules! field {
            ($name:literal, $parse:expr) => {
                $parse.unwrap_or_else(|_| {
                    errors.push($name);
                    Default::default()
                })
            };
        }
        let priorities = f.list("priorities");
        if priorities.len() > 4
            || priorities
                .iter()
                .any(|p| !matches!(p.as_str(), "low" | "medium" | "high" | "urgent"))
        {
            errors.push("priorities")
        }
        let q = Self {
            archived: field!(
                "archive",
                f.choice("archive", &["active", "archived"], "active")
            ) == "archived",
            children: field!("includeSubtasks", f.flag("includeSubtasks")),
            flat_subtasks: field!("flatSubtasks", f.flag("flatSubtasks")),
            search: field!("search", f.search()),
            limit: field!("limit", f.number("limit", 1, 100)),
            offset: field!("offset", f.number("offset", 0, i32::MAX)).unwrap_or(0),
            assignee_ids: field!("assigneeIds", f.id_list("assigneeIds", 100)),
            creator_ids: field!("creatorIds", f.id_list("creatorIds", 100)),
            tag_ids: field!("tagIds", f.id_list("tagIds", 100)),
            priorities,
            start_from: field!("startDateFrom", f.date("startDateFrom")),
            start_to: field!("startDateTo", f.date("startDateTo")),
            due_from: field!("dueDateFrom", f.date("dueDateFrom")),
            due_to: field!("dueDateTo", f.date("dueDateTo")),
        };
        if errors.is_empty() {
            Ok(q)
        } else {
            Err(errors)
        }
    }

    pub fn validate_ranges(&self) -> crate::http::ApiResult<()> {
        if self
            .start_from
            .zip(self.start_to)
            .is_some_and(|(from, to)| from > to)
            || self
                .due_from
                .zip(self.due_to)
                .is_some_and(|(from, to)| from > to)
        {
            Err(INVALID)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    // tasks/tests/task-list-query.dto.spec.ts
    use super::*;

    fn query(pairs: &[(&str, &str)]) -> Filters {
        Filters(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    #[test]
    fn accepts_independent_iso_boundaries() {
        let pairs = [
            ("startDateFrom", "2026-09-30T21:00:00.000Z"),
            ("startDateTo", "2026-10-01T20:59:59.999Z"),
            ("dueDateFrom", "2026-10-02T21:00:00.000Z"),
            ("dueDateTo", "2026-10-03T20:59:59.999Z"),
        ];
        let f = query(&pairs);
        let q = ColumnQuery::parse(&f).unwrap();
        for (v, (_, original)) in [q.start_from, q.start_to, q.due_from, q.due_to]
            .into_iter()
            .zip(pairs)
        {
            assert_eq!(
                v.unwrap()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                original
            )
        }
        assert!(ColumnQuery::parse(&query(&pairs[..1])).is_ok());
    }

    macro_rules! date_cases {
        ($test:ident,$key:literal) => {
            #[test]
            fn $test() {
                for v in ["invalid", "2026-02-30T00:00:00Z", "2026-13-01T00:00:00Z"] {
                    assert!(
                        ColumnQuery::parse(&query(&[($key, v)]))
                            .unwrap_err()
                            .contains(&$key)
                    );
                }
                assert!(
                    ColumnQuery::parse(&query(&[($key, "2026-10-01"), ($key, "2026-10-02")]))
                        .unwrap_err()
                        .contains(&$key)
                );
            }
        };
    }
    date_cases!(invalid_start_from, "startDateFrom");
    date_cases!(invalid_start_to, "startDateTo");
    date_cases!(invalid_due_from, "dueDateFrom");
    date_cases!(invalid_due_to, "dueDateTo");

    #[test]
    fn converts_lists_from_query_parameters() {
        let f = query(&[
            ("limit", "5"),
            ("offset", "0"),
            ("assigneeIds", "7,15"),
            ("creatorIds", "7"),
            ("creatorIds", "15,22"),
            ("priorities", "high,urgent"),
            ("tagIds", "3"),
            ("tagIds", "9"),
            ("includeSubtasks", "true"),
        ]);
        let q = ColumnQuery::parse(&f).unwrap();
        assert_eq!((q.limit, q.offset), (Some(5), 0));
        assert_eq!(q.assignee_ids, [7, 15]);
        assert_eq!(q.creator_ids, [7, 15, 22]);
        assert_eq!(q.priorities, ["high", "urgent"]);
        assert_eq!(q.tag_ids, [3, 9]);
        assert!(q.children);
    }
    #[test]
    fn reports_both_unknown_priority_and_invalid_boolean() {
        let err = ColumnQuery::parse(&query(&[
            ("priorities", "critical"),
            ("includeSubtasks", "yes"),
        ]))
        .unwrap_err();
        assert!(err.contains(&"priorities"));
        assert!(err.contains(&"includeSubtasks"));
    }
    macro_rules! creators {
        ($name:ident,$vals:expr) => {
            #[test]
            fn $name() {
                let f = query(&$vals.iter().map(|v| ("creatorIds", *v)).collect::<Vec<_>>());
                assert!(ColumnQuery::parse(&f).unwrap_err().contains(&"creatorIds"));
            }
        };
    }
    creators!(zero_creator, ["0"]);
    creators!(negative_creator, ["-1"]);
    creators!(fractional_creator, ["1.5"]);
    creators!(nonnumeric_creator, ["пользователь"]);
    creators!(too_many_creators, ["7"; 101]);
    #[test]
    fn missing_creators() {
        assert!(ColumnQuery::parse(&query(&[])).is_ok())
    }
    #[test]
    fn empty_creators() {
        assert!(ColumnQuery::parse(&query(&[("creatorIds[]", "")])).is_ok())
    }
}
