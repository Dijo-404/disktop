use disktop_core::{Error, Result};
use serde_json::{Map, Value};

pub type TomlTable = Map<String, Value>;

type Parsed<T> = std::result::Result<T, String>;

pub fn parse_toml(source: &str) -> Result<TomlTable> {
    let mut root = TomlTable::new();
    let mut current = String::new();
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    for (index, line) in source.split('\n').enumerate() {
        read_line(&mut root, &mut current, line).map_err(|reason| {
            Error::Invalid(format!("config.toml line {}: {reason}", index + 1))
        })?;
    }
    Ok(root)
}

fn read_line(root: &mut TomlTable, current: &mut String, line: &str) -> Parsed<()> {
    let line = strip_comment(line)?.trim();
    if line.is_empty() {
        return Ok(());
    }

    if let Some(header) = line.strip_prefix("[[") {
        let name = header
            .strip_suffix("]]")
            .ok_or("unterminated array-of-tables header")?
            .trim();
        if !is_bare_key(name) {
            return Err(format!("unsupported array-of-tables name '{name}'"));
        }
        match root.get_mut(name) {
            None => {
                root.insert(name.into(), Value::Array(vec![TomlTable::new().into()]));
            }
            Some(Value::Object(_)) => {
                return Err(format!(
                    "'{name}' is already a table, so it cannot also be an array of tables"
                ));
            }
            Some(value) if is_table_array(value) => {
                if let Value::Array(blocks) = value {
                    blocks.push(TomlTable::new().into());
                }
            }
            Some(_) => return Err(format!("key '{name}' is defined twice")),
        }
        *current = name.into();
        return Ok(());
    }

    if let Some(header) = line.strip_prefix('[') {
        let name = header
            .strip_suffix(']')
            .ok_or("unterminated table header")?
            .trim();
        if !is_bare_key(name) {
            return Err(format!("unsupported table name '{name}'"));
        }
        match root.get(name) {
            None => {}
            Some(Value::Object(_)) => return Err(format!("table '{name}' is defined twice")),
            Some(value) if is_table_array(value) => {
                return Err(format!(
                    "'{name}' is already an array of tables, so it cannot also be a table"
                ));
            }
            Some(_) => return Err(format!("key '{name}' is defined twice")),
        }
        root.insert(name.into(), TomlTable::new().into());
        *current = name.into();
        return Ok(());
    }

    let (key, value) = line.split_once('=').ok_or("expected 'key = value'")?;
    let key = key.trim();
    if !is_bare_key(key) {
        return Err(format!("unsupported key '{key}'"));
    }
    let table = open_table(root, current);
    if table.contains_key(key) {
        let prefix = if current.is_empty() { "" } else { "." };
        return Err(format!("key '{current}{prefix}{key}' is defined twice"));
    }
    table.insert(key.into(), parse_value(value.trim())?);
    Ok(())
}

fn open_table<'a>(root: &'a mut TomlTable, name: &str) -> &'a mut TomlTable {
    if name.is_empty() {
        return root;
    }
    let table = match &mut root[name] {
        Value::Array(blocks) => blocks.last_mut().and_then(Value::as_object_mut),
        table => table.as_object_mut(),
    };
    table.expect("a header creates the table it names")
}

pub(crate) fn is_table_array(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|blocks| !blocks.is_empty() && blocks.iter().all(Value::is_object))
}

fn is_bare_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn strip_comment(line: &str) -> Parsed<&str> {
    let mut in_string = false;
    let mut characters = line.char_indices();
    while let Some((index, character)) = characters.next() {
        match character {
            '\\' if in_string => {
                characters.next();
            }
            '"' => in_string = !in_string,
            '#' if !in_string => return Ok(&line[..index]),
            _ => {}
        }
    }
    if in_string {
        return Err("unterminated string".into());
    }
    Ok(line)
}

fn parse_value(text: &str) -> Parsed<Value> {
    if text.is_empty() {
        return Err("missing value".into());
    }
    if text.starts_with("\"\"\"") || text.starts_with('\'') {
        return Err("only basic double-quoted strings are supported".into());
    }
    if text.starts_with('{') {
        return Err("inline tables are not supported".into());
    }
    if text.starts_with('[') {
        return parse_array(text);
    }
    if text.starts_with('"') {
        return parse_string(text).map(Value::from);
    }
    if text == "true" || text == "false" {
        return Ok((text == "true").into());
    }
    if is_integer(text) {
        return Ok(text.parse::<i64>().map_or_else(
            |_| text.parse::<f64>().map_or(Value::Null, Value::from),
            Value::from,
        ));
    }
    Err(format!("unsupported value '{text}'"))
}

fn is_integer(text: &str) -> bool {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    digits == "0"
        || !digits.is_empty()
            && !digits.starts_with('0')
            && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn parse_array(text: &str) -> Parsed<Value> {
    let body = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or("arrays must close on the same line")?
        .trim();
    if body.is_empty() {
        return Ok(Value::Array(Vec::new()));
    }
    let mut elements = split_top_level(body);
    if elements.last() == Some(&"") {
        elements.pop();
    }
    elements
        .into_iter()
        .map(|element| match parse_value(element)? {
            Value::Array(_) => Err("nested arrays are not supported".into()),
            value => Ok(value),
        })
        .collect()
}

fn split_top_level(body: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut in_string) = (0, false);
    let mut characters = body.char_indices();
    while let Some((index, character)) = characters.next() {
        match character {
            '\\' if in_string => {
                characters.next();
            }
            '"' => in_string = !in_string,
            ',' if !in_string => {
                parts.push(body[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(body[start..].trim());
    parts
}

fn parse_string(text: &str) -> Parsed<String> {
    let body = text
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .ok_or("unterminated string")?;
    let mut value = String::with_capacity(body.len());
    let mut characters = body.chars();
    while let Some(character) = characters.next() {
        value.push(match character {
            '"' => {
                return Err(
                    "a string ends at its closing quote; separate array elements with a comma"
                        .into(),
                );
            }
            '\\' => match characters.next() {
                Some(escape @ ('"' | '\\')) => escape,
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                other => {
                    let escape = other.map(String::from).unwrap_or_default();
                    return Err(format!("unsupported escape '\\{escape}'"));
                }
            },
            plain => plain,
        });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_supported_subset_is_read_exactly() {
        for (source, expected) in [
            (
                "\u{feff}# Disktop configuration\r\nunits = \"iec\"\r\n\n[alerts]\nspace_threshold_percent = 90\nnotify = true\n\n[scan]\nexcludes = [\"/proc\", \"/sys\"]\n",
                json!({
                    "units": "iec",
                    "alerts": { "space_threshold_percent": 90, "notify": true },
                    "scan": { "excludes": ["/proc", "/sys"] },
                }),
            ),
            (r#"name = "tab\there""#, json!({ "name": "tab\there" })),
            (r#"path = "ends\\""#, json!({ "path": "ends\\" })),
            (r#"path = "a # b" # trailing"#, json!({ "path": "a # b" })),
            (
                r#"path = "quote \" inside""#,
                json!({ "path": "quote \" inside" }),
            ),
            (r#"a = ["/a", "b,c",]"#, json!({ "a": ["/a", "b,c"] })),
            (
                "a = [ ]\nb = +5\nc = -0\nd = -7",
                json!({ "a": [], "b": 5, "c": 0, "d": -7 }),
            ),
            (
                "[[rules]]\nname = \"first\"\n\n[[rules]]\nname = \"second\"\n[x]\n",
                json!({ "rules": [{ "name": "first" }, { "name": "second" }], "x": {} }),
            ),
        ] {
            assert_eq!(
                Value::Object(parse_toml(source).unwrap()),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn anything_else_is_an_error_with_its_line() {
        for (source, line, reason) in [
            ("name = \"unterminated", 1, "unterminated string"),
            (r#"name = "bad \q escape""#, 1, r"unsupported escape '\q'"),
            ("value = 1.5", 1, "unsupported value '1.5'"),
            ("value = 007", 1, "unsupported value '007'"),
            ("value = 2026-09-29", 1, "unsupported value"),
            ("value = { inline = true }", 1, "inline tables"),
            ("value = \"\"\"multi\"\"\"", 1, "only basic"),
            ("value = 'raw'", 1, "only basic"),
            ("value =", 1, "missing value"),
            ("value = [1", 1, "same line"),
            ("value = [[1]]", 1, "nested arrays"),
            ("a.b = 1", 1, "unsupported key 'a.b'"),
            ("novalue", 1, "expected 'key = value'"),
            ("[products", 1, "unterminated table header"),
            ("[[products]", 1, "unterminated array-of-tables header"),
            ("[a.b]", 1, "unsupported table name 'a.b'"),
            ("[[rules.nested]]", 1, "name 'rules.nested'"),
            ("a = 1\na = 2", 2, "key 'a' is defined twice"),
            ("[x]\na = 1\na = 2", 3, "key 'x.a' is defined twice"),
            ("[[x]]\na = 1\na = 2", 3, "key 'x.a' is defined twice"),
            ("[x]\n[x]", 2, "table 'x' is defined twice"),
            ("[x]\n[[x]]", 2, "already a table"),
            ("[[x]]\n[x]", 2, "already an array of tables"),
            (r#"a = ["/a" "/b"]"#, 1, "separate array elements"),
            (r#"a = ["/a", , "/b"]"#, 1, "missing value"),
        ] {
            let message = parse_toml(source).unwrap_err().to_string();
            assert!(
                message.starts_with(&format!("config.toml line {line}: ")),
                "{message}"
            );
            assert!(message.contains(reason), "{source}: {message}");
        }
    }

    #[test]
    fn a_header_never_drops_a_setting_already_written() {
        for source in ["x = 1\n[x]", "x = []\n[[x]]"] {
            let message = parse_toml(source).unwrap_err().to_string();
            assert_eq!(message, "config.toml line 2: key 'x' is defined twice");
        }
    }
}
