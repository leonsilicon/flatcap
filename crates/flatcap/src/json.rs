//! package.json helpers that read values as JavaScript does (truthiness, string checks).

use serde_json::{Map, Value};

pub fn is_object(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Object(_)))
}

/// A JavaScript truthiness test on a JSON value.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `leaves(value)`: every string and null of a target tree, `None` standing for null.
pub fn leaves(value: Option<&Value>) -> Vec<Option<String>> {
    match value {
        Some(Value::String(s)) => vec![Some(s.clone())],
        Some(Value::Null) => vec![None],
        Some(Value::Array(items)) => items.iter().flat_map(|v| leaves(Some(v))).collect(),
        Some(Value::Object(map)) => map.values().flat_map(|v| leaves(Some(v))).collect(),
        _ => Vec::new(),
    }
}

pub fn non_null_leaves(value: Option<&Value>) -> Vec<String> {
    leaves(value).into_iter().flatten().collect()
}

#[derive(Debug, Default, Clone)]
pub struct Entry {
    pub found: bool,
    pub targets: Vec<String>,
    pub circular: bool,
}

/// Node's exact match, then most-specific pattern semantics. A null exact entry blocks patterns.
pub fn map_entry(map: Option<&Value>, key: &str) -> Entry {
    let Some(Value::Object(map)) = map else {
        return Entry::default();
    };
    if let Some(value) = map.get(key) {
        return Entry {
            found: true,
            targets: non_null_leaves(Some(value)),
            circular: false,
        };
    }
    let mut patterns: Vec<&String> = map.keys().filter(|p| p.contains('*')).collect();
    patterns.sort_by(|a, b| {
        let first = |p: &str| p.find('*').unwrap_or(0) as i64;
        let length = |p: &str| p.encode_utf16().count() as i64;
        (first(b) - first(a))
            .cmp(&0)
            .then((length(b) - length(a)).cmp(&0))
    });
    for pattern in patterns {
        let mut parts = pattern.split('*');
        let prefix = parts.next().unwrap_or("");
        let suffix = parts.next().unwrap_or("");
        if key.starts_with(prefix)
            && key.ends_with(suffix)
            && key.encode_utf16().count()
                >= prefix.encode_utf16().count() + suffix.encode_utf16().count()
        {
            let matched = &key[prefix.len()..key.len() - suffix.len()];
            let targets = non_null_leaves(map.get(pattern.as_str()))
                .into_iter()
                .map(|s| s.replace('*', matched))
                .collect();
            return Entry {
                found: true,
                targets,
                circular: false,
            };
        }
    }
    Entry::default()
}

pub fn export_entry(manifest: Option<&Value>, subpath: &str) -> Entry {
    let value = manifest.and_then(|m| m.get("exports"));
    let no_dot_keys = match value {
        Some(Value::Object(map)) => !map.keys().any(|k| k.starts_with('.')),
        _ => false,
    };
    let direct = matches!(
        value,
        Some(Value::String(_)) | Some(Value::Null) | Some(Value::Array(_))
    ) || no_dot_keys;
    if direct {
        return if subpath == "." {
            Entry {
                found: value.is_some(),
                targets: non_null_leaves(value),
                circular: false,
            }
        } else {
            Entry::default()
        };
    }
    map_entry(value, subpath)
}

pub fn object_entries(value: Option<&Value>) -> Vec<(String, Value)> {
    match value {
        Some(Value::Object(map)) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

pub fn get_str<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}
