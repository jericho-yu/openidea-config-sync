use openidea_plugin::Error;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value};

pub fn split(text: &str) -> Result<(String, String), Error> {
    let mut syncable = parse(text)?;
    let mut sensitive = syncable.clone();
    let mut path = Vec::new();
    let has_sensitive = prune_tables(syncable.as_table_mut(), sensitive.as_table_mut(), &mut path);
    Ok((
        syncable.to_string(),
        if has_sensitive {
            sensitive.to_string()
        } else {
            String::new()
        },
    ))
}

pub fn merge(remote: &str, sensitive: &str) -> Result<String, Error> {
    let mut merged = parse(remote)?;
    if !sensitive.is_empty() {
        let sensitive = parse(sensitive)?;
        let mut path = Vec::new();
        merge_tables(merged.as_table_mut(), sensitive.as_table(), &mut path);
    }
    Ok(merged.to_string())
}

fn parse(text: &str) -> Result<DocumentMut, Error> {
    text.parse::<DocumentMut>()
        .map_err(|_| "settings.toml 不是有效的 TOML；请检查语法。".into())
}

fn prune_tables(syncable: &mut Table, sensitive: &mut Table, path: &mut Vec<String>) -> bool {
    let keys: Vec<String> = sensitive.iter().map(|(key, _)| key.to_string()).collect();
    let mut has_sensitive = false;
    for key in keys {
        path.push(key.clone());
        let item = sensitive.get_mut(&key).expect("item from cloned document");
        match item {
            Item::Value(value) => {
                if sensitive_name(&key) || value_contains_sensitive(value) {
                    syncable.remove(&key);
                    has_sensitive = true;
                } else {
                    sensitive.remove(&key);
                }
            }
            Item::Table(local_table) => {
                if sensitive_table(path) {
                    syncable.remove(&key);
                    has_sensitive = true;
                } else {
                    let child_has_sensitive = syncable
                        .get_mut(&key)
                        .and_then(Item::as_table_mut)
                        .is_some_and(|remote_table| prune_tables(remote_table, local_table, path));
                    if child_has_sensitive {
                        has_sensitive = true;
                    } else {
                        sensitive.remove(&key);
                    }
                }
            }
            Item::ArrayOfTables(local_tables) => {
                if sensitive_table(path) || arrays_contain_sensitive(local_tables, path) {
                    syncable.remove(&key);
                    has_sensitive = true;
                } else {
                    sensitive.remove(&key);
                }
            }
            Item::None => {
                sensitive.remove(&key);
            }
        }
        path.pop();
    }
    has_sensitive
}

fn arrays_contain_sensitive(arrays: &ArrayOfTables, path: &[String]) -> bool {
    arrays.iter().any(|table| {
        table.iter().any(|(key, item)| {
            let mut child_path = path.to_vec();
            child_path.push(key.to_string());
            match item {
                Item::Value(value) => sensitive_name(key) || value_contains_sensitive(value),
                Item::Table(table) => {
                    sensitive_table(&child_path) || table_contains_sensitive(table, &child_path)
                }
                Item::ArrayOfTables(arrays) => {
                    sensitive_table(&child_path) || arrays_contain_sensitive(arrays, &child_path)
                }
                Item::None => false,
            }
        })
    })
}

fn table_contains_sensitive(table: &Table, path: &[String]) -> bool {
    table.iter().any(|(key, item)| {
        let mut child_path = path.to_vec();
        child_path.push(key.to_string());
        match item {
            Item::Value(value) => sensitive_name(key) || value_contains_sensitive(value),
            Item::Table(table) => {
                sensitive_table(&child_path) || table_contains_sensitive(table, &child_path)
            }
            Item::ArrayOfTables(arrays) => {
                sensitive_table(&child_path) || arrays_contain_sensitive(arrays, &child_path)
            }
            Item::None => false,
        }
    })
}

fn value_contains_sensitive(value: &Value) -> bool {
    match value {
        Value::InlineTable(table) => table
            .iter()
            .any(|(key, value)| sensitive_name(key) || value_contains_sensitive(value)),
        Value::Array(array) => array.iter().any(value_contains_sensitive),
        _ => false,
    }
}

fn merge_tables(remote: &mut Table, sensitive: &Table, path: &mut Vec<String>) {
    for (key, local_item) in sensitive.iter() {
        path.push(key.to_string());
        if let Item::Table(local_table) = local_item
            && !sensitive_table(path)
            && let Some(remote_table) = remote.get_mut(key).and_then(Item::as_table_mut)
        {
            merge_tables(remote_table, local_table, path);
        } else {
            remote.insert(key, local_item.clone());
        }
        path.pop();
    }
}

fn sensitive_table(path: &[String]) -> bool {
    path.iter().any(|segment| {
        let name = segment.to_ascii_lowercase();
        sensitive_name(&name)
            || ["proxy", "ssh", "mcp"]
                .iter()
                .any(|word| name.contains(word))
    })
}

fn sensitive_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["password", "token", "secret", "credential", "passwd"]
        .iter()
        .any(|word| name.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_quoted_nested_and_multiline_values() {
        let source = r#"# keep this comment
fontSize = 14
"password" = """hunter2
second line"""
[editor]
family = "JetBrains Mono"
[ssh."work"]
host = "example.internal"
"apiToken" = "top-secret"
[editor.font]
size = 13
"#;
        let (syncable, secret) = split(source).unwrap();
        assert!(syncable.contains("# keep this comment"));
        assert!(syncable.contains("fontSize = 14"));
        assert!(syncable.contains("[editor.font]"));
        assert!(!syncable.contains("hunter2"));
        assert!(!syncable.contains("second line"));
        assert!(!syncable.contains("example.internal"));
        assert!(!syncable.contains("top-secret"));
        assert!(secret.contains("hunter2"));
        assert!(secret.contains("example.internal"));
        let restored = merge(&syncable, &secret).unwrap();
        assert!(restored.contains("hunter2"));
        assert!(restored.contains("example.internal"));
        let (again, _) = split(&restored).unwrap();
        assert_eq!(again, syncable);
    }

    #[test]
    fn preserves_normal_toml_exactly() {
        let source = "# heading\nfontSize=14 # keep spacing\n[editor]\nfont = 'JetBrains Mono'\n";
        let (syncable, secret) = split(source).unwrap();
        assert_eq!(syncable, source);
        assert!(secret.is_empty());
        assert_eq!(merge(&syncable, &secret).unwrap(), source);
    }

    #[test]
    fn keeps_arrays_with_sensitive_inline_tables_local() {
        let source = "servers = [{ host = \"one\", token = \"array-secret\" }]\ntheme = \"dark\"\n";
        let (syncable, secret) = split(source).unwrap();
        assert_eq!(syncable, "theme = \"dark\"\n");
        assert!(secret.contains("array-secret"));
        let restored = merge(&syncable, &secret).unwrap();
        assert!(restored.contains("array-secret"));
        assert!(restored.contains("theme = \"dark\""));
    }

    #[test]
    fn keeps_non_sensitive_siblings_in_nested_tables() {
        let source = "[server]\nhost = \"localhost\"\ncredentials = { user = \"me\", password = \"nested-secret\" }\n[server.limits]\ntimeout = 30\n";
        let (syncable, secret) = split(source).unwrap();
        assert!(syncable.contains("host = \"localhost\""));
        assert!(syncable.contains("timeout = 30"));
        assert!(!syncable.contains("nested-secret"));
        assert!(!syncable.contains("credentials"));
        let restored = merge(&syncable, &secret).unwrap();
        assert!(restored.contains("nested-secret"));
        assert!(restored.contains("timeout = 30"));
    }

    #[test]
    fn malformed_toml_does_not_echo_source() {
        let error = split("password = \"not-closed-secret")
            .unwrap_err()
            .to_string();
        assert!(error.contains("TOML"));
        assert!(!error.contains("not-closed-secret"));
        let error = merge("token = \"not-closed-remote-secret", "")
            .unwrap_err()
            .to_string();
        assert!(!error.contains("not-closed-remote-secret"));
    }
}
