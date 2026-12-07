use crate::{
    http::{ApiError, ApiResult},
    time::parse_date,
};
use axum::http::StatusCode;
use std::collections::BTreeSet;

pub const INVALID: ApiError = ApiError(StatusCode::BAD_REQUEST, "Некорректный фильтр задач");

pub struct Filters(pub Vec<(String, String)>);

impl Filters {
    pub fn one(&self, key: &str) -> ApiResult<Option<&str>> {
        let mut vals = self.0.iter().filter(|(k, _)| k == key);
        let first = vals.next().map(|(_, v)| v.as_str());
        if vals.next().is_some() {
            return Err(INVALID);
        }
        Ok(first)
    }
    pub fn choice<'a>(
        &'a self,
        key: &str,
        options: &[&str],
        default: &'a str,
    ) -> ApiResult<&'a str> {
        let v = self.one(key)?.unwrap_or(default);
        if options.contains(&v) {
            Ok(v)
        } else {
            Err(INVALID)
        }
    }
    pub fn flag(&self, key: &str) -> ApiResult<bool> {
        Ok(self.choice(key, &["true", "false"], "false")? == "true")
    }
    pub fn number(&self, key: &str, min: i32, max: i32) -> ApiResult<Option<i32>> {
        self.one(key)?
            .map(|v| {
                v.parse::<i32>()
                    .ok()
                    .filter(|n| (min..=max).contains(n))
                    .ok_or(INVALID)
            })
            .transpose()
    }
    pub fn list(&self, key: &str) -> Vec<String> {
        self.0
            .iter()
            .filter(|(k, _)| k == key || k.strip_suffix("[]") == Some(key))
            .flat_map(|(_, v)| v.split(','))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect()
    }
    pub fn ids(&self, key: &str, max: usize) -> ApiResult<Vec<i32>> {
        Ok(self
            .id_list(key, max)?
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }
    pub fn id_list(&self, key: &str, max: usize) -> ApiResult<Vec<i32>> {
        let vals = self.list(key);
        if vals.len() > max {
            return Err(INVALID);
        }
        vals.iter()
            .map(|s| s.parse::<i32>().ok().filter(|i| *i > 0).ok_or(INVALID))
            .collect()
    }
    pub fn date(&self, key: &str) -> ApiResult<Option<chrono::DateTime<chrono::Utc>>> {
        self.one(key)?
            .map(|v| parse_date(v).ok_or(INVALID))
            .transpose()
    }
    pub fn search(&self) -> ApiResult<&str> {
        let s = self.one("search")?.unwrap_or("");
        if s.chars().count() > 200 {
            return Err(INVALID);
        }
        Ok(s.trim())
    }
}
