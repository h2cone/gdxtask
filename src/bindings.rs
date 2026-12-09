//! Trimmed Godot `extension_api.json` generation for faster `gdext` builds.

use crate::{
    files::{ReplaceOptions, atomic_write},
    paths::ProjectPaths,
    process,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use toml_edit::{DocumentMut, Item, Table, value};

pub const DEFAULT_RECIPE_PATH: &str = "rust/bindings/classes.json";
pub const DEFAULT_OUTPUT_DIR: &str = "rust/bindings";
pub const DEFAULT_PROVENANCE_PATH: &str = "rust/bindings/source.json";
pub const DEFAULT_CARGO_CONFIG_PATH: &str = ".cargo/config.toml";
pub const DEFAULT_API_ENV_VAR: &str = "GDRUST_GODOT_API_JSON";

#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct BindingsArgs {
    #[cfg_attr(feature = "cli", arg(long))]
    pub check: bool,
}

/// Repository-relative paths and environment variable name used by `bindings`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BindingsConfig {
    pub recipe_path: PathBuf,
    pub output_dir: PathBuf,
    pub provenance_path: PathBuf,
    pub cargo_config_path: PathBuf,
    pub env_var: String,
}

impl Default for BindingsConfig {
    fn default() -> Self {
        Self {
            recipe_path: PathBuf::from(DEFAULT_RECIPE_PATH),
            output_dir: PathBuf::from(DEFAULT_OUTPUT_DIR),
            provenance_path: PathBuf::from(DEFAULT_PROVENANCE_PATH),
            cargo_config_path: PathBuf::from(DEFAULT_CARGO_CONFIG_PATH),
            env_var: DEFAULT_API_ENV_VAR.to_owned(),
        }
    }
}

#[derive(Deserialize)]
struct Recipe {
    api: String,
    #[serde(default)]
    binding_classes: Vec<String>,
    #[serde(default)]
    project_classes: Vec<String>,
}

/// Generate or verify trimmed Godot API bindings using the default repository paths.
pub fn execute(paths: &ProjectPaths, args: BindingsArgs) -> Result<()> {
    execute_with_config(paths, args, &BindingsConfig::default())
}

/// Generate or verify trimmed Godot API bindings using custom repository-relative paths.
pub fn execute_with_config(
    paths: &ProjectPaths,
    args: BindingsArgs,
    config: &BindingsConfig,
) -> Result<()> {
    let recipe_file = paths.root.join(&config.recipe_path);
    let recipe: Recipe = serde_json::from_slice(
        &fs::read(&recipe_file)
            .with_context(|| format!("failed to read {}", recipe_file.display()))?,
    )
    .with_context(|| format!("failed to parse {}", recipe_file.display()))?;

    let cargo = process::cargo_program();
    let metadata = Command::new(cargo.path())
        .current_dir(&paths.root)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--manifest-path",
        ])
        .arg(paths.rust_dir.join("Cargo.toml"))
        .output()
        .context("locate locked Godot API source")?;
    process::ensure_success(&metadata, "Godot API metadata")?;
    let metadata: Value = serde_json::from_slice(&metadata.stdout)?;
    let package = metadata["packages"]
        .as_array()
        .context("Cargo packages missing")?
        .iter()
        .find(|package| package["name"] == "gdextension-api")
        .context("locked gdextension-api package missing")?;
    let source_dir = Path::new(
        package["manifest_path"]
            .as_str()
            .context("API manifest path missing")?,
    )
    .parent()
    .context("API manifest has no parent")?;
    let api_path = source_dir
        .join("src")
        .join(&recipe.api)
        .join("extension_api.json");
    let original = fs::read(&api_path)
        .with_context(|| format!("failed to read Godot API JSON {}", api_path.display()))?;
    let roots = recipe
        .binding_classes
        .iter()
        .chain(&recipe.project_classes)
        .cloned()
        .collect();
    let trimmed = trim_api(serde_json::from_slice(&original)?, &roots)?;
    let mut bytes = serde_json::to_vec(&trimmed)?;
    bytes.push(b'\n');
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let output_dir_slash = forward_slashes(&config.output_dir);
    let relative = format!("{output_dir_slash}/extension_api-{}.json", &digest[..16]);

    let config_path = paths.root.join(&config.cargo_config_path);
    let original_config = fs::read_to_string(&config_path)
        .with_context(|| format!("failed to read {}", config_path.display()))?;
    let (updated_config, previous_output) =
        update_cargo_config(&original_config, &config.env_var, &relative)?;

    let class_count = trimmed["classes"].as_array().map_or(0, Vec::len);
    let provenance = serde_json::json!({
        "api": recipe.api,
        "source": package["source"],
        "source_sha256": format!("{:x}", Sha256::digest(&original)),
        "output_sha256": digest,
        "classes": class_count,
    });
    let provenance = format!("{}\n", serde_json::to_string_pretty(&provenance)?);
    let provenance_rel = forward_slashes(&config.provenance_path);
    let cargo_config_rel = forward_slashes(&config.cargo_config_path);

    for (rel_label, rel_path, file_bytes) in [
        (relative.as_str(), Path::new(&relative), bytes.as_slice()),
        (
            provenance_rel.as_str(),
            config.provenance_path.as_path(),
            provenance.as_bytes(),
        ),
        (
            cargo_config_rel.as_str(),
            config.cargo_config_path.as_path(),
            updated_config.as_bytes(),
        ),
    ] {
        let path = paths.root.join(rel_path);
        if fs::read(&path).ok().as_deref() == Some(file_bytes) {
            continue;
        }
        ensure!(
            !args.check,
            "{rel_label} is stale; run cargo xtask bindings"
        );
        atomic_write(&path, file_bytes, &ReplaceOptions::default())?;
    }

    if !args.check
        && let Some(previous) = previous_output
        && previous != relative
    {
        remove_stale_generated_api(&paths.root, &config.output_dir, &previous)?;
    }

    println!(
        "Godot API bindings {}: {class_count} classes",
        if args.check { "valid" } else { "generated" },
    );
    Ok(())
}

fn forward_slashes(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned()
}

fn update_cargo_config(
    raw: &str,
    env_var: &str,
    relative_value: &str,
) -> Result<(String, Option<String>)> {
    let mut config = raw
        .parse::<DocumentMut>()
        .context("failed to parse .cargo/config.toml")?;
    let previous_output = config
        .get("env")
        .and_then(|env| env.get(env_var))
        .and_then(|entry| entry.get("value"))
        .and_then(Item::as_str)
        .map(str::to_owned);

    if let Some(env) = config.get("env").and_then(Item::as_inline_table).cloned() {
        config["env"] = Item::Table(env.into_table());
    } else if config.get("env").is_none() {
        config["env"] = Item::Table(Table::new());
    }
    if let Some(mut key) = config.as_table_mut().key_mut("env") {
        key.leaf_decor_mut().clear();
    }
    if config["env"].get(env_var).is_none() {
        config["env"][env_var] = Item::Value(toml_edit::InlineTable::new().into());
    }
    config["env"][env_var]["value"] = value(relative_value);
    config["env"][env_var]["relative"] = value(true);
    Ok((config.to_string(), previous_output))
}

fn remove_stale_generated_api(root: &Path, output_dir: &Path, previous: &str) -> Result<()> {
    let previous = Path::new(previous);
    let generated_hash = previous
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("extension_api-"))
        .and_then(|name| name.strip_suffix(".json"));
    let expected_parent = forward_slashes(output_dir);
    let previous_parent = previous.parent().map(forward_slashes);
    if previous_parent.as_deref() == Some(expected_parent.as_str())
        && generated_hash.is_some_and(|hash| {
            hash.len() == 16 && hash.chars().all(|character| character.is_ascii_hexdigit())
        })
    {
        let path = root.join(previous);
        if path.is_file() {
            fs::remove_file(&path)
                .with_context(|| format!("failed to remove stale bindings {}", path.display()))?;
        }
    }
    Ok(())
}

/// Prune an `extension_api.json` document to the inheritance closure of `roots`,
/// removing members, singletons, native structures, and utility functions that
/// reference excluded classes while preserving ABI metadata and method hashes.
pub fn trim_api(mut api: Value, roots: &BTreeSet<String>) -> Result<Value> {
    let classes: BTreeMap<_, _> = api["classes"]
        .as_array()
        .context("API classes missing")?
        .iter()
        .map(|class| {
            Ok((
                class["name"]
                    .as_str()
                    .context("class name missing")?
                    .to_owned(),
                class.clone(),
            ))
        })
        .collect::<Result<_>>()?;
    let mut selected = BTreeSet::new();
    for root in roots {
        let mut name = Some(root.as_str());
        while let Some(current) = name {
            if !selected.insert(current.to_owned()) {
                break;
            }
            let class = classes
                .get(current)
                .with_context(|| format!("Godot API class {current} missing"))?;
            name = class.get("inherits").and_then(Value::as_str);
        }
    }
    let excluded: BTreeSet<_> = classes
        .keys()
        .filter(|name| !selected.contains(*name))
        .cloned()
        .collect();
    let mut excluded_types = excluded;
    let natives = api["native_structures"]
        .as_array()
        .context("API native structures missing")?;
    loop {
        let previous_count = excluded_types.len();
        for native in natives {
            if !type_allowed(
                native["format"].as_str().context("native format missing")?,
                &excluded_types,
            ) {
                excluded_types.insert(
                    native["name"]
                        .as_str()
                        .context("native name missing")?
                        .to_owned(),
                );
            }
        }
        if excluded_types.len() == previous_count {
            break;
        }
    }
    api["classes"]
        .as_array_mut()
        .unwrap()
        .retain(|class| selected.contains(class["name"].as_str().unwrap()));
    for class in api["classes"].as_array_mut().unwrap() {
        for section in ["methods", "signals", "properties"] {
            if let Some(members) = class.get_mut(section).and_then(Value::as_array_mut) {
                members.retain(|member| member_allowed(member, &excluded_types));
            }
        }
    }
    api["singletons"]
        .as_array_mut()
        .context("API singletons missing")?
        .retain(|singleton| selected.contains(singleton["type"].as_str().unwrap()));
    api["native_structures"]
        .as_array_mut()
        .unwrap()
        .retain(|native| !excluded_types.contains(native["name"].as_str().unwrap()));
    api["utility_functions"]
        .as_array_mut()
        .context("API utility functions missing")?
        .retain(|member| member_allowed(member, &excluded_types));
    Ok(api)
}

fn type_allowed(ty: &str, excluded: &BTreeSet<String>) -> bool {
    ty.split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .all(|part| !excluded.contains(part))
}

fn member_allowed(member: &Value, excluded: &BTreeSet<String>) -> bool {
    let mut types = Vec::new();
    for field in [
        member.get("type"),
        member.get("return_type"),
        member
            .get("return_value")
            .and_then(|value| value.get("type")),
    ] {
        if let Some(ty) = field.and_then(Value::as_str) {
            types.push(ty);
        }
    }
    if let Some(arguments) = member.get("arguments").and_then(Value::as_array) {
        types.extend(
            arguments
                .iter()
                .filter_map(|argument| argument["type"].as_str()),
        );
    }
    types.into_iter().all(|ty| type_allowed(ty, excluded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn reduced_api_keeps_abi_data_and_method_hashes_and_closes_over_inheritance() -> Result<()> {
        let api = serde_json::json!({
            "header": {"version_major": 4, "version_minor": 7},
            "builtin_class_sizes": [{"build_configuration": "float_64", "sizes": [1, 2]}],
            "classes": [
                {"name": "Object"},
                {"name": "Base", "inherits": "Object"},
                {"name": "Used", "inherits": "Base", "methods": [
                    {"name": "keep", "hash": 123, "return_value": {"type": "Base"}},
                    {"name": "drop_array", "return_value": {"type": "typedarray::Unused"}},
                    {"name": "drop_enum", "arguments": [{"type": "enum::Unused.Mode"}]},
                    {"name": "drop_native", "arguments": [{"type": "const RemovedNative*"}]}
                ], "signals": [{"name": "removed", "arguments": [{"type": "Unused"}]}]},
                {"name": "Unused"}
            ],
            "singletons": [{"name": "Used", "type": "Used"}, {"name": "Unused", "type": "Unused"}],
            "native_structures": [{"name": "RemovedNative", "format": "Unused* item"}],
            "utility_functions": [{"name": "ok", "return_type": "Object"}, {"name": "removed", "return_type": "Unused"}]
        });
        let reduced = trim_api(api.clone(), &BTreeSet::from(["Used".to_owned()]))?;
        assert_eq!(reduced["header"], api["header"]);
        assert_eq!(reduced["builtin_class_sizes"], api["builtin_class_sizes"]);
        assert_eq!(reduced["classes"].as_array().unwrap().len(), 3);
        assert_eq!(
            reduced["classes"][2]["methods"],
            serde_json::json!([api["classes"][2]["methods"][0]])
        );
        assert!(
            reduced["classes"][2]["signals"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(reduced["native_structures"].as_array().unwrap().is_empty());
        assert_eq!(reduced["singletons"].as_array().unwrap().len(), 1);
        assert_eq!(reduced["utility_functions"].as_array().unwrap().len(), 1);
        assert!(trim_api(api, &BTreeSet::from(["Missing".to_owned()])).is_err());
        Ok(())
    }

    #[test]
    fn updates_cargo_config_from_missing_or_existing_env_table() -> Result<()> {
        let initial = "[alias]\nxtask = \"run --manifest-path xtask/Cargo.toml --\"\n";
        let (created, previous) = update_cargo_config(
            initial,
            DEFAULT_API_ENV_VAR,
            "rust/bindings/extension_api-0123456789abcdef.json",
        )?;
        assert_eq!(previous, None);
        assert!(created.contains("extension_api-0123456789abcdef.json"));
        assert!(created.contains("relative = true"));

        let (updated, previous) = update_cargo_config(
            &created,
            DEFAULT_API_ENV_VAR,
            "rust/bindings/extension_api-fedcba9876543210.json",
        )?;
        assert_eq!(
            previous.as_deref(),
            Some("rust/bindings/extension_api-0123456789abcdef.json")
        );
        assert!(updated.contains("extension_api-fedcba9876543210.json"));
        Ok(())
    }

    #[test]
    fn cleanup_only_removes_generated_hash_files_in_output_dir() -> Result<()> {
        let temp = TempDir::new()?;
        let output_dir = Path::new("rust/bindings");
        fs::create_dir_all(temp.path().join(output_dir))?;
        let stale = temp
            .path()
            .join("rust/bindings/extension_api-0123456789abcdef.json");
        let keep = temp.path().join("rust/bindings/classes.json");
        let outside = temp.path().join("extension_api-0123456789abcdef.json");
        fs::write(&stale, "{}")?;
        fs::write(&keep, "{}")?;
        fs::write(&outside, "{}")?;

        remove_stale_generated_api(
            temp.path(),
            output_dir,
            "rust/bindings/extension_api-0123456789abcdef.json",
        )?;
        assert!(!stale.exists());
        remove_stale_generated_api(temp.path(), output_dir, "rust/bindings/classes.json")?;
        assert!(keep.exists());
        remove_stale_generated_api(
            temp.path(),
            output_dir,
            "extension_api-0123456789abcdef.json",
        )?;
        assert!(outside.exists());
        Ok(())
    }
}
