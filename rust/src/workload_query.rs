use crate::filters::Filters;
use chrono::{DateTime, Utc};

#[derive(Debug)]
pub(crate) struct WorkloadQuery {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub debt: Option<DateTime<Utc>>,
    pub users: Vec<i32>,
    pub production_only: bool,
}

impl WorkloadQuery {
    pub fn parse(filters: &Filters) -> Result<Self, &'static str> {
        let start = filters.date("start").ok().flatten().ok_or("start")?;
        let end = filters.date("end").ok().flatten().ok_or("end")?;
        let debt = filters.date("debtBefore").map_err(|_| "debtBefore")?;
        let users = filters.ids("erpUserIds", 250).map_err(|_| "erpUserIds")?;
        let production_only = filters
            .flag("onlyProductionProjects")
            .map_err(|_| "onlyProductionProjects")?;
        if end <= start || end - start > chrono::Duration::days(31) {
            return Err("end");
        }
        if debt.is_some_and(|d| d > start) {
            return Err("debtBefore");
        }
        if users.is_empty()
            && filters
                .0
                .iter()
                .any(|(k, _)| k.trim_end_matches("[]") == "erpUserIds")
        {
            return Err("erpUserIds");
        }
        Ok(Self {
            start,
            end,
            debt,
            users,
            production_only,
        })
    }
}

#[cfg(test)]
mod reference {
    use super::*;
    fn parse(value: &str) -> Result<WorkloadQuery, &'static str> {
        WorkloadQuery::parse(&Filters(
            [
                ("start", "2026-11-01T00:00:00Z"),
                ("end", "2026-11-15T00:00:00Z"),
                ("onlyProductionProjects", value),
            ]
            .map(|(k, v)| (k.into(), v.into()))
            .to_vec(),
        ))
    }
    #[test]
    fn true_flag() {
        assert!(parse("true").unwrap().production_only)
    }
    #[test]
    fn false_flag() {
        assert!(!parse("false").unwrap().production_only)
    }
    #[test]
    fn implicit_boolean() {
        assert_eq!(parse("yes").unwrap_err(), "onlyProductionProjects")
    }
}
