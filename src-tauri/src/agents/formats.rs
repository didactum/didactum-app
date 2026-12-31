//! Format-preserving edits of the coding agents' own config files.
//!
//! Every change is "set or remove the value at a path". Comments, ordering and unrelated
//! settings stay as the user wrote them; an edit that cannot be proven safe is refused.

use jsonc_parser::cst::{CstInputValue, CstObject, CstRootNode};
use jsonc_parser::ParseOptions;
use serde_json::{Map, Value};
use toml_edit::{DocumentMut, Item, Table};
use yaml_rust2::{Yaml, YamlLoader};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// JSON with comments and trailing commas; plain JSON is a subset.
    Jsonc,
    Toml,
    Yaml,
}

/// A path step `name=<x>` selects the list item whose `name` is `<x>`.
const BY_NAME: &str = "name=";

/// The document as data. An empty or comment-only file is an empty object.
pub fn parse(format: Format, text: &str) -> Result<Value, String> {
    let value = match format {
        Format::Jsonc => {
            let root = CstRootNode::parse(text, &ParseOptions::default()).map_err(|e| e.to_string())?;
            match root.value() {
                Some(_) => root.to_serde_value().ok_or("unreadable JSON")?,
                None => Value::Object(Map::new()),
            }
        }
        Format::Toml => {
            let doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
            table_to_json(doc.as_table())
        }
        Format::Yaml => {
            let docs = YamlLoader::load_from_str(text).map_err(|e| e.to_string())?;
            match docs.as_slice() {
                [] | [Yaml::Null] => Value::Object(Map::new()),
                [doc] => yaml_to_json(doc),
                _ => return Err("more than one YAML document".into()),
            }
        }
    };
    match value {
        Value::Object(_) => Ok(value),
        _ => Err("the file does not hold a settings object".into()),
    }
}

/// The value at `path`, if the document has one.
pub fn get<'a>(doc: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(doc, |at, step| match step.strip_prefix(BY_NAME) {
        Some(name) => at.as_array()?.iter().find(|item| item["name"] == name),
        None => at.as_object()?.get(step),
    })
}

/// Set (`Some`) or remove (`None`) the value at `path`, returning the new text.
pub fn edit(format: Format, text: &str, path: &[String], value: Option<&Value>) -> Result<String, String> {
    match format {
        Format::Jsonc => edit_jsonc(text, path, value),
        Format::Toml => edit_toml(text, path, value),
        Format::Yaml => {
            let next = edit_yaml(text, path, value)?;
            // Line editing is only trusted when the parsed result is exactly what was asked for.
            let mut expected = parse(format, text)?;
            apply(&mut expected, path, value);
            if parse(format, &next).ok() != Some(expected) {
                return Err("this YAML layout cannot be edited safely; change it by hand".into());
            }
            Ok(next)
        }
    }
}

/// [`edit`] on parsed data.
fn apply(doc: &mut Value, path: &[String], value: Option<&Value>) {
    let Some((step, rest)) = path.split_first() else {
        return;
    };
    if let Some(name) = step.strip_prefix(BY_NAME) {
        if !doc.is_array() {
            *doc = Value::Array(Vec::new());
        }
        let Some(list) = doc.as_array_mut() else { return };
        let at = list.iter().position(|item| item["name"] == name);
        match (at, value) {
            (Some(at), Some(v)) => list[at] = v.clone(),
            (Some(at), None) => {
                list.remove(at);
            }
            (None, Some(v)) => list.push(v.clone()),
            (None, None) => {}
        }
        return;
    }
    if !doc.is_object() {
        *doc = Value::Object(Map::new());
    }
    let Some(map) = doc.as_object_mut() else { return };
    if rest.is_empty() {
        match value {
            Some(v) => map.insert(step.clone(), v.clone()),
            None => map.remove(step),
        };
    } else if value.is_some() || map.contains_key(step) {
        let child = map.entry(step.clone()).or_insert(Value::Null);
        apply(child, rest, value);
        // `models:` with no items left reads back as null.
        if child.as_array().is_some_and(Vec::is_empty) || child.as_object().is_some_and(Map::is_empty) {
            *child = Value::Null;
        }
    }
}

/* ---------------- JSON / JSONC ---------------- */

fn input(value: &Value) -> CstInputValue {
    match value {
        Value::Null => CstInputValue::Null,
        Value::Bool(b) => CstInputValue::Bool(*b),
        Value::Number(n) => CstInputValue::Number(n.to_string()),
        Value::String(s) => CstInputValue::String(s.clone()),
        Value::Array(items) => CstInputValue::Array(items.iter().map(input).collect()),
        Value::Object(map) => {
            CstInputValue::Object(map.iter().map(|(k, v)| (k.clone(), input(v))).collect())
        }
    }
}

fn edit_jsonc(text: &str, path: &[String], value: Option<&Value>) -> Result<String, String> {
    let root = CstRootNode::parse(text, &ParseOptions::default()).map_err(|e| e.to_string())?;
    let mut object: CstObject = root
        .object_value_or_create()
        .ok_or("the file does not hold a settings object")?;
    let (leaf, parents) = path.split_last().ok_or("empty path")?;
    for step in parents {
        let next = if value.is_some() {
            object.ensure_multiline();
            object
                .object_value_or_create(step)
                .ok_or_else(|| format!("\"{step}\" is not an object"))?
        } else {
            match object.object_value(step) {
                Some(next) => next,
                None => return Ok(text.to_string()),
            }
        };
        object = next;
    }
    match (object.get(leaf), value) {
        (Some(prop), Some(v)) => prop.set_value(input(v)),
        (Some(prop), None) => prop.remove(),
        (None, Some(v)) => {
            object.ensure_multiline();
            object.append(leaf, input(v));
        }
        (None, None) => {}
    }
    let mut out = root.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/* ---------------- TOML ---------------- */

fn toml_value(value: &Value) -> Result<toml_edit::Value, String> {
    Ok(match value {
        Value::Bool(b) => (*b).into(),
        Value::String(s) => s.as_str().into(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64().ok_or("unsupported number")?.into(),
        },
        Value::Array(items) => {
            let mut list = toml_edit::Array::new();
            for item in items {
                list.push(toml_value(item)?);
            }
            list.into()
        }
        Value::Object(map) => {
            let mut table = toml_edit::InlineTable::new();
            for (k, v) in map {
                table.insert(k, toml_value(v)?);
            }
            table.into()
        }
        Value::Null => return Err("TOML has no null".into()),
    })
}

fn toml_item(value: &Value) -> Result<Item, String> {
    match value {
        Value::Object(map) => {
            let mut table = Table::new();
            for (k, v) in map {
                table.insert(k, toml_item(v)?);
            }
            Ok(Item::Table(table))
        }
        other => Ok(Item::Value(toml_value(other)?)),
    }
}

fn edit_toml(text: &str, path: &[String], value: Option<&Value>) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let (leaf, parents) = path.split_last().ok_or("empty path")?;
    let mut table: &mut Table = doc.as_table_mut();
    for step in parents {
        if !table.contains_key(step) {
            if value.is_none() {
                return Ok(text.to_string());
            }
            let mut parent = Table::new();
            parent.set_implicit(true);
            table.insert(step, Item::Table(parent));
        }
        table = table
            .get_mut(step)
            .and_then(Item::as_table_mut)
            .ok_or_else(|| format!("[{step}] is not a table"))?;
    }
    match value {
        Some(v) => {
            let mut item = toml_item(v)?;
            // Replaced in place, the key keeps the comment above it and the value the one beside it.
            match table.get_mut(leaf) {
                Some(old) => {
                    if let (Some(old), Some(new)) = (old.as_value(), item.as_value_mut()) {
                        *new.decor_mut() = old.decor().clone();
                    }
                    *old = item;
                }
                None => {
                    table.insert(leaf, item);
                }
            }
        }
        None => {
            table.remove(leaf);
        }
    }
    Ok(doc.to_string())
}

fn table_to_json(table: &Table) -> Value {
    Value::Object(table.iter().map(|(k, v)| (k.to_string(), item_to_json(v))).collect())
}

fn item_to_json(item: &Item) -> Value {
    match item {
        Item::None => Value::Null,
        Item::Value(v) => value_to_json(v),
        Item::Table(t) => table_to_json(t),
        Item::ArrayOfTables(list) => Value::Array(list.iter().map(table_to_json).collect()),
    }
}

fn value_to_json(value: &toml_edit::Value) -> Value {
    use toml_edit::Value as T;
    match value {
        T::String(s) => Value::String(s.value().clone()),
        T::Integer(i) => Value::from(*i.value()),
        T::Float(f) => Value::from(*f.value()),
        T::Boolean(b) => Value::Bool(*b.value()),
        T::Datetime(d) => Value::String(d.value().to_string()),
        T::Array(a) => Value::Array(a.iter().map(value_to_json).collect()),
        T::InlineTable(t) => Value::Object(t.iter().map(|(k, v)| (k.to_string(), value_to_json(v))).collect()),
    }
}

/* ---------------- YAML ---------------- */

fn yaml_to_json(yaml: &Yaml) -> Value {
    match yaml {
        Yaml::Real(s) => s.parse::<f64>().map_or_else(|_| Value::String(s.clone()), Value::from),
        Yaml::Integer(i) => Value::from(*i),
        Yaml::String(s) => Value::String(s.clone()),
        Yaml::Boolean(b) => Value::Bool(*b),
        Yaml::Array(a) => Value::Array(a.iter().map(yaml_to_json).collect()),
        Yaml::Hash(h) => Value::Object(
            h.iter()
                .map(|(k, v)| {
                    let key = match k {
                        Yaml::String(s) => s.clone(),
                        other => yaml_to_json(other).to_string(),
                    };
                    (key, yaml_to_json(v))
                })
                .collect(),
        ),
        _ => Value::Null,
    }
}

fn yaml_scalar(value: &Value) -> String {
    match value {
        Value::String(s) => {
            let plain = s.starts_with(|c: char| c.is_ascii_alphabetic())
                && !s.ends_with(':')
                && s.chars().all(|c| c.is_ascii_alphanumeric() || "_./:-".contains(c))
                && !["true", "false", "null", "yes", "no", "on", "off"]
                    .contains(&s.to_ascii_lowercase().as_str());
            if plain {
                s.clone()
            } else {
                Value::String(s.clone()).to_string()
            }
        }
        other => other.to_string(),
    }
}

/// `key: value` as block lines at `indent`.
fn yaml_entry(key: &str, value: &Value, indent: usize) -> Vec<String> {
    let pad = " ".repeat(indent);
    let key = yaml_scalar(&Value::String(key.to_string()));
    match value {
        Value::Object(map) if !map.is_empty() => {
            let mut lines = vec![format!("{pad}{key}:")];
            for (k, v) in map {
                lines.extend(yaml_entry(k, v, indent + 2));
            }
            lines
        }
        Value::Array(items) if items.iter().all(|i| !i.is_object() && !i.is_array()) => {
            let inline: Vec<String> = items.iter().map(yaml_scalar).collect();
            vec![format!("{pad}{key}: [{}]", inline.join(", "))]
        }
        Value::Array(items) => {
            let mut lines = vec![format!("{pad}{key}:")];
            for item in items {
                lines.extend(yaml_item(item, indent + 2));
            }
            lines
        }
        other => vec![format!("{pad}{key}: {}", yaml_scalar(other))],
    }
}

/// One `- ...` list item at `indent`.
fn yaml_item(value: &Value, indent: usize) -> Vec<String> {
    let pad = " ".repeat(indent);
    let Value::Object(map) = value else {
        return vec![format!("{pad}- {}", yaml_scalar(value))];
    };
    // `name` leads, as these files are written by hand.
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by_key(|k| k.as_str() != "name");
    let mut lines: Vec<String> = keys.iter().flat_map(|k| yaml_entry(k, &map[*k], indent + 2)).collect();
    if let Some(first) = lines.first_mut() {
        *first = format!("{pad}- {}", &first[indent + 2..]);
    }
    lines
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_blank(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with('#')
}

/// `key: rest` at column `indent`, returning `rest` without its comment.
fn key_line<'a>(line: &'a str, key: &str, indent: usize) -> Option<&'a str> {
    if indent_of(line) != indent {
        return None;
    }
    let body = &line[indent..];
    let rest = [key.to_string(), format!("\"{key}\""), format!("'{key}'")]
        .iter()
        .find_map(|spelling| body.strip_prefix(spelling.as_str())?.strip_prefix(':'))?;
    let rest = rest.split(" #").next().unwrap_or_default().trim();
    Some(if rest.starts_with('#') { "" } else { rest })
}

/// End (exclusive) of the block opened at `start`: deeper lines, and for a top-level list the
/// `- ` lines at the same column. Trailing blanks and comments are not part of it.
fn block_end(lines: &[String], start: usize, indent: usize) -> usize {
    let mut end = start + 1;
    for (at, line) in lines.iter().enumerate().skip(start + 1) {
        if is_blank(line) {
            continue;
        }
        let depth = indent_of(line);
        let list_at_same_column = depth == indent && line[depth..].starts_with('-') && !lines[start][indent..].starts_with('-');
        if depth <= indent && !list_at_same_column {
            break;
        }
        end = at + 1;
    }
    end
}

fn edit_yaml(text: &str, path: &[String], value: Option<&Value>) -> Result<String, String> {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let unsupported = || "this YAML layout cannot be edited safely; change it by hand".to_string();
    let top = path.first().ok_or("empty path")?;
    let found = lines.iter().position(|l| key_line(l, top, 0).is_some());

    match (path.len(), found) {
        // A top-level setting.
        (1, Some(at)) => {
            if block_end(&lines, at, 0) != at + 1 {
                return Err(unsupported());
            }
            match value {
                Some(v) => {
                    let comment = lines[at].find(" #").map(|c| lines[at][c..].to_string());
                    let mut next = yaml_entry(top, v, 0);
                    if let Some(comment) = comment {
                        next[0].push_str(&comment);
                    }
                    lines.splice(at..=at, next);
                }
                None => {
                    lines.remove(at);
                }
            }
        }
        (1, None) => {
            if let Some(v) = value {
                lines.extend(yaml_entry(top, v, 0));
            }
        }
        // A child of a top-level mapping, or an item of a top-level list.
        (2, found) => {
            let leaf = &path[1];
            let by_name = leaf.strip_prefix(BY_NAME);
            let Some(at) = found else {
                if let Some(v) = value {
                    lines.push(format!("{top}:"));
                    lines.extend(match by_name {
                        Some(_) => yaml_item(v, 2),
                        None => yaml_entry(leaf, v, 2),
                    });
                }
                return Ok(join(lines));
            };
            match key_line(&lines[at], top, 0).unwrap_or_default() {
                "" => {}
                "[]" | "{}" | "null" | "~" => {
                    if value.is_none() {
                        return Ok(text.to_string());
                    }
                    lines[at] = format!("{top}:");
                }
                _ => return Err(unsupported()),
            }
            let end = block_end(&lines, at, 0);
            let first = (at + 1..end).find(|&i| !is_blank(&lines[i]));
            let depth = first.map_or(2, |i| indent_of(&lines[i]));
            let existing = (at + 1..end).find(|&i| match by_name {
                Some(name) => {
                    indent_of(&lines[i]) == depth
                        && lines[i][depth..].starts_with('-')
                        && item_name(&lines[i..block_end(&lines, i, depth)]).as_deref() == Some(name)
                }
                None => key_line(&lines[i], leaf, depth).is_some(),
            });
            let next = value.map(|v| match by_name {
                Some(_) => yaml_item(v, depth),
                None => yaml_entry(leaf, v, depth),
            });
            match existing {
                Some(start) => {
                    let stop = block_end(&lines, start, depth);
                    lines.splice(start..stop, next.unwrap_or_default());
                }
                None => {
                    let insert_at = if by_name.is_some() { end } else { at + 1 };
                    lines.splice(insert_at..insert_at, next.unwrap_or_default());
                }
            }
        }
        _ => return Err(unsupported()),
    }
    Ok(join(lines))
}

fn item_name(lines: &[String]) -> Option<String> {
    let block = lines.join("\n");
    let docs = YamlLoader::load_from_str(&block).ok()?;
    docs.first()?.as_vec()?.first()?["name"].as_str().map(str::to_string)
}

fn join(lines: Vec<String>) -> String {
    if lines.is_empty() {
        return String::new();
    }
    lines.join("\n") + "\n"
}
