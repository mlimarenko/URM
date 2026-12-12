//! Validated column predicates for the paginated table endpoints.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sqlx::{Postgres, QueryBuilder};
use time::{Date, Month};

const MAX_BYTES: usize = 8_192;
const MAX_FIELDS: usize = 16;
const MAX_VALUES: usize = 50;
const MAX_TEXT_CHARS: usize = 200;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Kind {
    Text,
    Values,
    Enum(&'static [&'static str]),
    Uuid,
    Date,
    Number,
    Set(&'static [&'static str]),
}

#[derive(Debug)]
pub(crate) struct Field {
    pub(crate) name: &'static str,
    pub(crate) expression: &'static str,
    pub(crate) kind: Kind,
}

#[derive(Debug)]
enum Predicate {
    Text(&'static str, String),
    Values(&'static str, Vec<String>, bool),
    Date(&'static str, Option<Date>, Option<Date>),
    Number(&'static str, Option<f64>, Option<f64>),
}

#[derive(Debug, Default)]
pub(crate) struct Filters(Vec<Predicate>);

impl Filters {
    pub(crate) fn parse(raw: Option<&str>, fields: &'static [Field]) -> Result<Self, String> {
        let Some(raw) = raw else {
            return Ok(Self::default());
        };
        if raw.len() > MAX_BYTES {
            return Err("filters must be at most 8192 bytes".to_owned());
        }
        let values: BTreeMap<String, Value> =
            serde_json::from_str(raw).map_err(|_| "filters must be a JSON object".to_owned())?;
        if values.len() > MAX_FIELDS {
            return Err("filters must contain at most 16 columns".to_owned());
        }
        let mut predicates = Vec::with_capacity(values.len());
        for (name, value) in values {
            let field = fields
                .iter()
                .find(|field| field.name == name)
                .ok_or_else(|| "filters contains an unsupported column".to_owned())?;
            let object = value
                .as_object()
                .ok_or_else(|| format!("filters.{} must be an object", field.name))?;
            if let Some(predicate) = parse_field(field, object)? {
                predicates.push(predicate);
            }
        }
        Ok(Self(predicates))
    }

    pub(crate) fn push(&self, builder: &mut QueryBuilder<Postgres>) {
        for predicate in &self.0 {
            match predicate {
                Predicate::Text(expression, pattern) => {
                    builder
                        .push(" and (")
                        .push(expression)
                        .push(") ilike ")
                        .push_bind(pattern.clone())
                        .push(" escape '\\'");
                }
                Predicate::Values(expression, values, set) => {
                    builder.push(" and (").push(expression).push(")");
                    if *set {
                        builder.push(" && ").push_bind(values.clone()).push("::text[]");
                    } else {
                        builder.push("::text = any(").push_bind(values.clone()).push("::text[])");
                    }
                }
                Predicate::Date(expression, from, to) => {
                    if let Some(from) = from {
                        builder.push(" and (").push(expression).push(") >= ").push_bind(*from);
                    }
                    if let Some(to) = to {
                        builder.push(" and (").push(expression).push(") <= ").push_bind(*to);
                    }
                }
                Predicate::Number(expression, from, to) => {
                    if let Some(from) = from {
                        builder.push(" and (").push(expression).push(") >= ").push_bind(*from);
                    }
                    if let Some(to) = to {
                        builder.push(" and (").push(expression).push(") <= ").push_bind(*to);
                    }
                }
            }
        }
    }
}

fn parse_field(field: &Field, object: &Map<String, Value>) -> Result<Option<Predicate>, String> {
    let allowed: &[&str] = match field.kind {
        Kind::Text => &["text"],
        Kind::Values | Kind::Enum(_) | Kind::Uuid | Kind::Set(_) => &["values"],
        Kind::Date | Kind::Number => &["from", "to"],
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(format!("filters.{} contains an unsupported operator", field.name));
    }
    match field.kind {
        Kind::Text => {
            let Some(text) = string_value(object, "text")? else {
                return Ok(None);
            };
            let text = text.trim();
            if text.contains('\0') {
                return Err(format!("filters.{} text must not contain NUL", field.name));
            }
            if text.chars().count() > MAX_TEXT_CHARS {
                return Err(format!("filters.{} text must be at most 200 characters", field.name));
            }
            if text.is_empty() {
                return Ok(None);
            }
            let escaped = text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            Ok(Some(Predicate::Text(field.expression, format!("%{escaped}%"))))
        }
        Kind::Values | Kind::Enum(_) | Kind::Set(_) => {
            let values = selection(object)?;
            if matches!(field.kind, Kind::Enum(allowed) | Kind::Set(allowed)
                if values.iter().any(|value| !allowed.contains(&value.as_str())))
            {
                return Err(format!("filters.{} contains an invalid selection", field.name));
            }
            Ok((!values.is_empty()).then_some(Predicate::Values(
                field.expression,
                values,
                matches!(field.kind, Kind::Set(_)),
            )))
        }
        Kind::Uuid => {
            let values = selection(object)?
                .into_iter()
                .map(|value| {
                    value
                        .parse::<sqlx::types::Uuid>()
                        .map(|id| id.to_string())
                        .map_err(|_| format!("filters.{} requires UUID values", field.name))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok((!values.is_empty()).then_some(Predicate::Values(field.expression, values, false)))
        }
        Kind::Date => {
            let from = string_value(object, "from")?.map(parse_date).transpose()?;
            let to = string_value(object, "to")?.map(parse_date).transpose()?;
            validate_order(from, to)?;
            Ok((from.is_some() || to.is_some()).then_some(Predicate::Date(
                field.expression,
                from,
                to,
            )))
        }
        Kind::Number => {
            let from = string_value(object, "from")?.map(parse_number).transpose()?;
            let to = string_value(object, "to")?.map(parse_number).transpose()?;
            validate_order(from, to)?;
            Ok((from.is_some() || to.is_some()).then_some(Predicate::Number(
                field.expression,
                from,
                to,
            )))
        }
    }
}

fn string_value<'a>(object: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    object
        .get(key)
        .map(|value| value.as_str().ok_or_else(|| format!("filter {key} must be a string")))
        .transpose()
}

fn selection(object: &Map<String, Value>) -> Result<Vec<String>, String> {
    let Some(value) = object.get("values") else {
        return Ok(Vec::new());
    };
    let values = value.as_array().ok_or_else(|| "filter values must be an array".to_owned())?;
    if values.len() > MAX_VALUES {
        return Err("filter values must contain at most 50 selections".to_owned());
    }
    let mut result = values
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|value| {
                    !value.is_empty()
                        && !value.contains('\0')
                        && value.chars().count() <= MAX_TEXT_CHARS
                })
                .map(str::to_owned)
                .ok_or_else(|| "filter selections must be nonempty bounded strings".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    result.sort_unstable();
    result.dedup();
    Ok(result)
}

fn parse_date(raw: &str) -> Result<Date, String> {
    let invalid = || "filter dates must be valid YYYY-MM-DD dates".to_owned();
    let bytes = raw.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes.iter().enumerate().any(|(i, byte)| i != 4 && i != 7 && !byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    let year = raw[..4].parse::<i32>().map_err(|_| invalid())?;
    if year == 0 {
        return Err(invalid());
    }
    let month =
        Month::try_from(raw[5..7].parse::<u8>().map_err(|_| invalid())?).map_err(|_| invalid())?;
    let day = raw[8..].parse::<u8>().map_err(|_| invalid())?;
    Date::from_calendar_date(year, month, day).map_err(|_| invalid())
}

fn parse_number(raw: &str) -> Result<f64, String> {
    let number = raw
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| "filter number bounds must be finite numbers".to_owned())?;
    Ok(number)
}

fn validate_order<T: PartialOrd>(from: Option<T>, to: Option<T>) -> Result<(), String> {
    if matches!((from, to), (Some(from), Some(to)) if from > to) {
        return Err("filter lower bound must not exceed upper bound".to_owned());
    }
    Ok(())
}
