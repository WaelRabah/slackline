//! Plugin manifests: `~/.config/slackline/plugins/<id>.toml`.
//!
//! A manifest describes a plugin process without containing anything secret. Secrets
//! are named here and read from the Keychain by the daemon when the plugin asks.
//!
//! ```toml
//! [plugin]
//! id = "gitlab"
//! name = "GitLab"
//! version = "0.1.0"
//! exec = "plugin-gitlab"
//! enabled = false
//! capabilities = ["activity", "read", "send"]
//!
//! [settings]
//! projects = ["team/api"]
//!
//! [secrets]
//! token = "slackline.plugin.gitlab.token"
//! ```

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use slackline_core::{Capability, SourceId};

/// A file larger than this is not parsed. Manifests are small.
pub const MAX_MANIFEST_BYTES: usize = 256 << 10;

#[derive(Debug, Clone, PartialEq)]
pub struct PluginManifest {
    pub id: SourceId,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    /// An absolute path, or a command name looked up on `PATH`.
    pub exec: String,
    /// Plugins are off until the user turns them on.
    pub enabled: bool,
    pub capabilities: Vec<Capability>,
    /// Settings the plugin may see. TOML here, JSON on the wire.
    pub settings: toml::Table,
    /// Setting name to Keychain entry name.
    pub secrets: BTreeMap<String, String>,
}

/// A manifest that cannot be used. `reason` never quotes the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{file}: {reason}")]
pub struct ManifestError {
    pub file: String,
    pub reason: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
struct File {
    #[serde(default)]
    plugin: Section,
    #[serde(default)]
    settings: toml::Table,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "snake_case")]
struct Section {
    id: String,
    name: String,
    version: String,
    description: Option<String>,
    exec: String,
    enabled: bool,
    capabilities: Vec<Capability>,
}

/// Parses one manifest. `file` names it in errors.
pub fn parse_manifest(text: &str, file: &str) -> Result<PluginManifest, ManifestError> {
    let reject = |reason| ManifestError {
        file: file.to_string(),
        reason,
    };
    let parsed: File = toml::from_str(text).map_err(|_| reject("invalid manifest TOML"))?;
    let section = parsed.plugin;
    let id = SourceId::parse(&section.id)
        .map_err(|_| reject("plugin.id must be a source id such as gitlab"))?;
    if section.name.trim().is_empty() || section.name.chars().count() > 64 {
        return Err(reject("plugin.name is required (at most 64 characters)"));
    }
    if section.version.chars().count() > 32 {
        return Err(reject("plugin.version is at most 32 characters"));
    }
    if section.exec.trim().is_empty() || section.exec.contains(['\r', '\n']) {
        return Err(reject("plugin.exec must name the plugin executable"));
    }
    if parsed
        .secrets
        .iter()
        .any(|(setting, entry)| !is_entry_name(setting) || !is_entry_name(entry))
    {
        return Err(reject(
            "secrets must map a setting name to a Keychain entry name",
        ));
    }
    let mut capabilities = section.capabilities;
    capabilities.sort();
    capabilities.dedup();
    Ok(PluginManifest {
        id,
        name: section.name,
        version: section.version,
        description: section
            .description
            .filter(|description| !description.trim().is_empty()),
        exec: section.exec,
        enabled: section.enabled,
        capabilities,
        settings: parsed.settings,
        secrets: parsed.secrets,
    })
}

/// Entry names are used as Keychain item names: plain, short, printable ASCII.
fn is_entry_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Reads every `*.toml` manifest in `dir`, sorted by plugin id.
///
/// A missing directory means no plugins are installed; it is not created here.
pub fn load_manifests(dir: &Path) -> Result<Vec<PluginManifest>, ManifestError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => {
            return Err(ManifestError {
                file: dir.display().to_string(),
                reason: "cannot read the plugins directory",
            });
        }
    };
    let mut manifests = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "toml") {
            continue;
        }
        let data = std::fs::read(&path).map_err(|_| manifest_error(&path, "cannot be read"))?;
        if data.len() > MAX_MANIFEST_BYTES {
            return Err(manifest_error(&path, "is too large"));
        }
        let text =
            String::from_utf8(data).map_err(|_| manifest_error(&path, "is not UTF-8 text"))?;
        let manifest = parse_manifest(&text, &path.display().to_string())?;
        if path.file_stem().and_then(|stem| stem.to_str()) != Some(manifest.id.as_str()) {
            return Err(manifest_error(&path, "must be named after its plugin.id"));
        }
        manifests.push(manifest);
    }
    manifests.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(manifests)
}

fn manifest_error(path: &Path, reason: &'static str) -> ManifestError {
    ManifestError {
        file: path.display().to_string(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
        [plugin]
        id = "gitlab"
        name = "GitLab"
        version = "0.1.0"
        description = "Merge requests and issues"
        exec = "plugin-gitlab"
        enabled = true
        capabilities = ["send", "activity", "send"]

        [settings]
        host = "gitlab.com"
        projects = ["team/api"]

        [secrets]
        token = "slackline.plugin.gitlab.token"
    "#;

    fn rejects(text: &str, reason: &'static str) {
        let error = parse_manifest(text, "gitlab.toml").unwrap_err();
        assert_eq!(error.reason, reason, "{error}");
        assert_eq!(error.to_string(), format!("gitlab.toml: {reason}"));
    }

    #[test]
    fn a_manifest_parses_with_sorted_unique_capabilities() {
        let manifest = parse_manifest(GOOD, "gitlab.toml").unwrap();
        assert_eq!(manifest.id.as_str(), "gitlab");
        assert_eq!(manifest.name, "GitLab");
        assert!(manifest.enabled);
        assert_eq!(manifest.exec, "plugin-gitlab");
        assert_eq!(
            manifest.description.as_deref(),
            Some("Merge requests and issues")
        );
        assert_eq!(
            manifest.capabilities,
            vec![Capability::Activity, Capability::Send]
        );
        assert_eq!(manifest.settings["host"].as_str(), Some("gitlab.com"));
        assert_eq!(
            manifest.secrets.get("token").map(String::as_str),
            Some("slackline.plugin.gitlab.token")
        );
    }

    #[test]
    fn plugins_are_disabled_until_enabled() {
        let minimal = "[plugin]\nid = \"monday\"\nname = \"Monday.com\"\nexec = \"/opt/plugins/plugin-monday\"\n";
        let manifest = parse_manifest(minimal, "monday.toml").unwrap();
        assert!(!manifest.enabled);
        assert!(manifest.capabilities.is_empty());
        assert!(manifest.settings.is_empty());
        assert!(manifest.description.is_none());
        assert_eq!(manifest.version, "");
    }

    #[test]
    fn invalid_manifests_are_rejected_with_fixed_reasons() {
        rejects(
            "[settings]\nhost = 1\n",
            "plugin.id must be a source id such as gitlab",
        );
        rejects("", "plugin.id must be a source id such as gitlab");
        rejects("[plugin]\nid = 3\n", "invalid manifest TOML");
        rejects(
            "[plugin]\nid = \"GitLab\"\nname = \"x\"\nexec = \"y\"\n",
            "plugin.id must be a source id such as gitlab",
        );
        rejects(
            "[plugin]\nid = \"gitlab\"\nname = \" \"\nexec = \"y\"\n",
            "plugin.name is required (at most 64 characters)",
        );
        rejects(
            "[plugin]\nid = \"gitlab\"\nname = \"x\"\n",
            "plugin.exec must name the plugin executable",
        );
        rejects(
            "[plugin]\nid = \"gitlab\"\nname = \"x\"\nexec = \"a\nb\"\n",
            "invalid manifest TOML",
        );
        rejects(
            &format!(
                "[plugin]\nid = \"gitlab\"\nname = \"x\"\nexec = \"y\"\nversion = \"{}\"\n",
                "v".repeat(33)
            ),
            "plugin.version is at most 32 characters",
        );
        rejects(
            "[plugin]\nid = \"gitlab\"\nname = \"x\"\nexec = \"y\"\n[secrets]\ntoken = \"has space\"\n",
            "secrets must map a setting name to a Keychain entry name",
        );
        rejects(
            "[plugin]\nid = \"gitlab\"\nname = \"x\"\nexec = \"y\"\ncapabilities = [\"teleport\"]\n",
            "invalid manifest TOML",
        );
    }

    #[test]
    fn manifests_are_loaded_by_file_name() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_manifests(dir.path()).unwrap().is_empty());

        let plugins = dir.path().join("plugins");
        std::fs::create_dir(&plugins).unwrap();
        let monday = "[plugin]\nid = \"monday\"\nname = \"Monday\"\nexec = \"m\"\n";
        std::fs::write(plugins.join("monday.toml"), monday).unwrap();
        std::fs::write(plugins.join("gitlab.toml"), GOOD).unwrap();
        std::fs::write(plugins.join("notes.txt"), "ignored").unwrap();
        std::fs::write(plugins.join("gitlab.toml.bak"), "ignored").unwrap();
        let loaded = load_manifests(&plugins).unwrap();
        assert_eq!(
            loaded.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["gitlab", "monday"]
        );

        std::fs::write(
            plugins.join("monday.toml"),
            "[plugin]\nid = \"gitlab\"\nname = \"Monday\"\nexec = \"m\"\n",
        )
        .unwrap();
        let error = load_manifests(&plugins).unwrap_err();
        assert!(error.file.ends_with("monday.toml"), "{error}");
        assert_eq!(error.reason, "must be named after its plugin.id");

        std::fs::write(
            plugins.join("monday.toml"),
            "x".repeat(MAX_MANIFEST_BYTES + 1),
        )
        .unwrap();
        assert_eq!(load_manifests(&plugins).unwrap_err().reason, "is too large");
        std::fs::write(plugins.join("monday.toml"), monday).unwrap();

        std::fs::create_dir(plugins.join("nested.toml")).unwrap();
        assert_eq!(
            load_manifests(&plugins).unwrap_err().reason,
            "cannot be read"
        );
        dir.close().unwrap();
    }
}
