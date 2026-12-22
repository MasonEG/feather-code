//! Plugin folders, and enabling and disabling plugins in the config.
use super::*;

/// User-level plugins directory (`$XDG_CONFIG_HOME/feather-code/plugins` or `~/.config/feather-code/plugins`).
pub fn user_plugins_dir() -> PathBuf {
    if cfg!(test) {
        // Tests must neither depend on nor run the developer's own plugins.
        return std::env::temp_dir().join(format!("feather-no-user-plugins-{}", std::process::id()));
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("feather-code")
        .join("plugins")
}

/// Whether plugin `id` is enabled in `cfg` (defaults to `true`).
pub fn is_plugin_enabled(cfg: &Value, id: &str) -> bool {
    if let Some(b) = cfg
        .get("plugins")
        .and_then(|p| p.get("enabled"))
        .and_then(|m| m.get(id))
        .and_then(Value::as_bool)
    {
        return b;
    }
    if let Some(arr) = cfg
        .get("plugins")
        .and_then(|p| p.get("disabled"))
        .and_then(Value::as_array)
    {
        if arr.iter().any(|v| v.as_str() == Some(id)) {
            return false;
        }
    }
    true
}

/// Enable or disable plugin `id` in `cfg`.
pub fn set_plugin_enabled(cfg: &mut Value, id: &str, enabled: bool) {
    let plugins = ensure_plugins_object(cfg);
    if let Some(arr) = plugins.get_mut("disabled").and_then(Value::as_array_mut) {
        arr.retain(|v| v.as_str() != Some(id));
    }
    let enabled_map = plugins
        .entry("enabled")
        .or_insert_with(|| Value::Object(Map::new()));
    if !enabled_map.is_object() {
        *enabled_map = Value::Object(Map::new());
    }
    if let Some(obj) = enabled_map.as_object_mut() {
        obj.insert(id.to_string(), Value::Bool(enabled));
    }
}

/// Add a custom plugin directory to `cfg["plugins"]["dirs"]`.
pub fn add_plugin_dir(cfg: &mut Value, path: &str) -> Result<String, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("plugin directory path is empty".to_string());
    }
    let expanded = expand_tilde(trimmed);
    if !expanded.is_dir() {
        return Err(format!("not a directory: {}", expanded.display()));
    }
    let normalized = expanded
        .canonicalize()
        .unwrap_or(expanded)
        .to_string_lossy()
        .into_owned();

    let plugins = ensure_plugins_object(cfg);
    let dirs = plugins
        .entry("dirs")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !dirs.is_array() {
        *dirs = Value::Array(Vec::new());
    }
    if let Some(arr) = dirs.as_array_mut() {
        if !arr.iter().any(|v| v.as_str() == Some(normalized.as_str())) {
            arr.push(Value::String(normalized.clone()));
        }
    }
    Ok(normalized)
}

/// Remove a custom plugin directory from `cfg["plugins"]["dirs"]`. Returns whether it was listed.
pub fn remove_plugin_dir(cfg: &mut Value, path: &str) -> bool {
    let canon = |p: &str| {
        let p = expand_tilde(p.trim());
        p.canonicalize().unwrap_or(p)
    };
    let gone = canon(path);
    let Some(arr) = cfg
        .get_mut("plugins")
        .and_then(|p| p.get_mut("dirs"))
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    let before = arr.len();
    arr.retain(|v| v.as_str().is_none_or(|s| canon(s) != gone));
    arr.len() != before
}

/// The registered folder that a custom plugin was found in: the plugin's own, or one holding several plugins.
pub fn registered_dir_of(cfg: &Value, root: &Path) -> Option<String> {
    let root = root.canonicalize().ok()?;
    let dirs = cfg.get("plugins")?.get("dirs")?.as_array()?;
    dirs.iter()
        .filter_map(Value::as_str)
        .find(|d| {
            expand_tilde(d)
                .canonicalize()
                .is_ok_and(|c| c == root || root.parent() == Some(c.as_path()))
        })
        .map(String::from)
}

fn ensure_plugins_object(cfg: &mut Value) -> &mut Map<String, Value> {
    if !cfg.is_object() {
        *cfg = Value::Object(Map::new());
    }
    let root = cfg.as_object_mut().expect("cfg is object");
    let entry = root
        .entry("plugins")
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    entry.as_object_mut().expect("plugins is object")
}

pub(super) fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        home().join(rest)
    } else if path == "~" {
        home()
    } else {
        PathBuf::from(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests_support::*;

    #[test]
    fn config_helpers_roundtrip() {
        let mut cfg = json!({});
        assert!(is_plugin_enabled(&cfg, "alpha"));
        set_plugin_enabled(&mut cfg, "alpha", false);
        assert!(!is_plugin_enabled(&cfg, "alpha"));
        set_plugin_enabled(&mut cfg, "alpha", true);
        assert!(is_plugin_enabled(&cfg, "alpha"));

        let d = temp_dir("cfgdir");
        let added = add_plugin_dir(&mut cfg, d.to_str().unwrap()).unwrap();
        assert!(!added.is_empty());
        assert_eq!(cfg["plugins"]["dirs"].as_array().unwrap().len(), 1);
        remove_plugin_dir(&mut cfg, d.to_str().unwrap());
        assert_eq!(cfg["plugins"]["dirs"].as_array().unwrap().len(), 0);

        // A plugin inside a registered folder: removing the plugin's own path changes nothing.
        write_file(&d.join("one/.feather-code/plugin.json"), r#"{"name": "one"}"#);
        add_plugin_dir(&mut cfg, d.to_str().unwrap()).unwrap();
        let one = d.join("one");
        assert!(!remove_plugin_dir(&mut cfg, one.to_str().unwrap()));
        let holder = registered_dir_of(&cfg, &one).unwrap();
        assert!(remove_plugin_dir(&mut cfg, &holder));
        assert!(registered_dir_of(&cfg, &one).is_none());

        let _ = std::fs::remove_dir_all(&d);
    }
}
