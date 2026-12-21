//! package.json helpers that read values as JavaScript does (truthiness, string checks).

use serde_json::Value;
use std::borrow::Cow;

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

/// Every string of a target tree. Null, which excludes a path, is not one.
pub fn targets(value: Option<&Value>) -> Vec<&str> {
    fn collect<'v>(value: &'v Value, out: &mut Vec<&'v str>) {
        match value {
            Value::String(s) => out.push(s),
            Value::Array(items) => items.iter().for_each(|v| collect(v, out)),
            Value::Object(map) => map.values().for_each(|v| collect(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(value) = value {
        collect(value, &mut out);
    }
    out
}

#[derive(Debug, Default, Clone)]
pub struct Entry<'v> {
    pub found: bool,
    pub targets: Vec<Cow<'v, str>>,
    pub circular: bool,
}

impl<'v> Entry<'v> {
    fn of(value: Option<&'v Value>) -> Entry<'v> {
        Entry {
            found: true,
            targets: targets(value).into_iter().map(Cow::Borrowed).collect(),
            circular: false,
        }
    }
}

/// Node's exact match, then most-specific pattern semantics. A null exact entry blocks patterns.
pub fn map_entry<'v>(map: Option<&'v Value>, key: &str) -> Entry<'v> {
    let Some(Value::Object(map)) = map else {
        return Entry::default();
    };
    if let Some(value) = map.get(key) {
        return Entry::of(Some(value));
    }
    // The longest prefix before `*` wins, then the longest pattern.
    let mut best: Option<((usize, usize), &str, &Value)> = None;
    for (pattern, value) in map {
        let Some((prefix, suffix)) = pattern.split_once('*') else {
            continue;
        };
        let suffix = suffix.split('*').next().unwrap_or("");
        if key.len() < prefix.len() + suffix.len() {
            continue;
        }
        let Some(matched) = key
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
        else {
            continue;
        };
        let rank = (prefix.len(), pattern.len());
        if best.is_none_or(|(other, _, _)| rank > other) {
            best = Some((rank, matched, value));
        }
    }
    let Some((_, matched, value)) = best else {
        return Entry::default();
    };
    Entry {
        found: true,
        targets: targets(Some(value))
            .into_iter()
            .map(|target| Cow::Owned(target.replace('*', matched)))
            .collect(),
        circular: false,
    }
}

pub fn export_entry<'v>(manifest: Option<&'v Value>, subpath: &str) -> Entry<'v> {
    let value = manifest.and_then(|m| m.get("exports"));
    let direct = match value {
        Some(Value::Object(map)) => !map.keys().any(|k| k.starts_with('.')),
        Some(Value::String(_) | Value::Null | Value::Array(_)) => true,
        _ => false,
    };
    if !direct {
        map_entry(value, subpath)
    } else if subpath == "." {
        Entry::of(value)
    } else {
        Entry::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_most_specific_pattern_wins() {
        let map = json!({
            "#*": "./any/*", "#a/*": "./a/*", "#a/*.js": "./js/*", "#a/b*": "./b/*",
            "#a/exact": "./exact", "#a/none": null, "#x*x": "./x/*"
        });
        let one = |key: &str| {
            let entry = map_entry(Some(&map), key);
            (entry.found, entry.targets.join(","))
        };
        assert_eq!(one("#q"), (true, "./any/q".into()));
        assert_eq!(one("#a/q"), (true, "./a/q".into()));
        assert_eq!(one("#a/q.js"), (true, "./js/q".into()));
        assert_eq!(one("#a/bq"), (true, "./b/q".into()));
        assert_eq!(one("#a/exact"), (true, "./exact".into()));
        assert_eq!(one("#a/none"), (true, "".into()));
        // A pattern's two halves cannot share a character.
        assert_eq!(one("#x"), (true, "./any/x".into()));
        assert_eq!(one("q"), (false, "".into()));
    }
}
