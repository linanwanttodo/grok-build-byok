//! Writes the Glass (Molten) interface language into Cursor's preferences.
//!
//! The Glass window renders from its own prefs file and ignores `argv.json`;
//! the editor half only ships English messages, so the language choice here
//! governs the surface the user actually looks at.
use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

use crate::{Error, Result};

/// Translation bundles bundled with the Glass renderer.
const LANGUAGES: &[&str] = &[
    "de", "es", "fr", "ja", "ko", "pt", "pt-PT", "sv", "zh-CN", "en",
];

pub fn apply(choice: &str) -> Result<String> {
    let path = prefs_path()?;
    let system = system_language();
    let language = resolve(choice, &system);
    apply_at(&path, language)?;
    Ok(language.to_owned())
}

fn prefs_path() -> Result<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .ok_or_else(|| Error::Config("cannot resolve the user config directory".into()))?;
    Ok(config.join("Cursor/molten/prefs.json"))
}

fn system_language() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|key| std::env::var(key).ok())
        .map(|value| canonical_from_locale(&value))
        .unwrap_or_else(|| "en".into())
}

fn canonical_from_locale(locale: &str) -> String {
    let base = locale
        .split(['.', '@'])
        .next()
        .unwrap_or_default()
        .replace('_', "-")
        .to_ascii_lowercase();
    if base.starts_with("zh") {
        return "zh-CN".into();
    }
    if base.starts_with("pt") {
        return if base.starts_with("pt-br") {
            "pt".into()
        } else {
            "pt-PT".into()
        };
    }
    let short = base.split('-').next().unwrap_or_default();
    for language in ["ja", "ko", "de", "fr", "es", "sv"] {
        if short == language {
            return language.into();
        }
    }
    "en".into()
}

/// `system` follows the OS locale; anything unrecognized falls back to it too
/// so a bad stored value never leaves the interface in an untranslated state
/// the user did not pick.
fn resolve<'a>(choice: &'a str, system: &'a str) -> &'a str {
    let trimmed = choice.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("system") {
        return system;
    }
    LANGUAGES
        .iter()
        .find(|language| language.eq_ignore_ascii_case(trimmed))
        .copied()
        .unwrap_or(system)
}

fn apply_at(path: &Path, language: &str) -> Result<()> {
    let mut prefs: Value = match fs::read_to_string(path) {
        Ok(source) => serde_json::from_str(&source)
            .map_err(|error| Error::Config(format!("cannot parse {}: {error}", path.display())))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error.into()),
    };
    let object = prefs
        .as_object_mut()
        .ok_or_else(|| Error::Config(format!("{} is not an object", path.display())))?;
    object.insert("language".into(), Value::String(language.into()));
    object.insert("i18nGate".into(), Value::Bool(true));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_string_pretty(&prefs)?)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_locales_map_onto_bundled_languages() {
        assert_eq!(canonical_from_locale("zh_CN.UTF-8"), "zh-CN");
        assert_eq!(canonical_from_locale("zh_TW.UTF-8"), "zh-CN");
        assert_eq!(canonical_from_locale("ja_JP"), "ja");
        assert_eq!(canonical_from_locale("ko_KR.UTF-8"), "ko");
        assert_eq!(canonical_from_locale("de_DE"), "de");
        assert_eq!(canonical_from_locale("fr_FR.UTF-8"), "fr");
        assert_eq!(canonical_from_locale("es_ES"), "es");
        assert_eq!(canonical_from_locale("sv_SE.UTF-8"), "sv");
        assert_eq!(canonical_from_locale("pt_BR.UTF-8"), "pt");
        assert_eq!(canonical_from_locale("pt_PT.UTF-8"), "pt-PT");
        assert_eq!(canonical_from_locale("en_US.UTF-8"), "en");
        assert_eq!(canonical_from_locale("C"), "en");
    }

    #[test]
    fn explicit_choices_win_and_unknown_values_follow_the_system() {
        assert_eq!(resolve("zh-CN", "en"), "zh-CN");
        assert_eq!(resolve("pt-PT", "en"), "pt-PT");
        assert_eq!(resolve("system", "zh-CN"), "zh-CN");
        assert_eq!(resolve("", "ja"), "ja");
        assert_eq!(resolve("klingon", "zh-CN"), "zh-CN");
    }

    #[test]
    fn applying_preserves_unrelated_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Cursor/molten/prefs.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"i18nGate":false,"language":"en","glassSettingsImported":true}"#,
        )
        .unwrap();
        apply_at(&path, "zh-CN").unwrap();
        let prefs: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(prefs["language"], "zh-CN");
        assert_eq!(prefs["i18nGate"], true);
        assert_eq!(prefs["glassSettingsImported"], true);
    }

    #[test]
    fn applying_creates_a_missing_preferences_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Cursor/molten/prefs.json");
        apply_at(&path, "de").unwrap();
        let prefs: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(prefs["language"], "de");
    }
}
