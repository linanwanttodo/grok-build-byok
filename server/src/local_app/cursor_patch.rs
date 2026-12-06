//! Restores `--test-backend-url` routing in Cursor 3.32.
//!
//! Cursor 3.32 stopped forwarding command-line arguments to the renderer, so
//! `environmentService.testBackendUrl` is always undefined and both the model
//! catalog and Agent credentials fall back to the official backend. The patch
//! injects the value into the window creation config and stops the main process
//! from stripping the switch before it parses its arguments.
//!
//! Both edits are located by code structure, not by the minified identifiers
//! of one build: those change on every Cursor release. A build that lost an
//! anchor is reported instead of being patched halfway or skipped silently.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, LazyLock},
    time::SystemTime,
};

use parking_lot::Mutex;
use regex::{Captures, Regex};
use serde::Serialize;
use serde_json::Value;

use crate::{Error, Result};

/// A minified JavaScript identifier.
const IDENTIFIER: &str = "[A-Za-z_$][A-Za-z0-9_$]*";
const ARGUMENT_FILTER: &str = "command-line argument filter";
const WINDOW_CONFIGURATION: &str = "window configuration object";
/// The property that hands the backend URL to a renderer window. It is read
/// from `environmentMainService.args`, so the value follows `argv.json`.
const INJECTED_KEY: &str =
    "\"test-backend-url\":this.environmentMainService.args[\"test-backend-url\"],";

/// VS Code drops the switches it does not know before a window sees them, and
/// Cursor 3.32 put `--test-backend-url` on that list. The function returns the
/// arguments untouched once `after_gate` makes its condition read `|| true`.
fn argv_filter(after_gate: &str) -> Regex {
    Regex::new(&format!(
        concat!(
            r"const (?P<list>{IDENTIFIER})=(?P<set>{IDENTIFIER})\.filter\((?P<key>{IDENTIFIER})=>",
            r"(?P<args>{IDENTIFIER})\[(?P<key2>{IDENTIFIER})\]!==void 0\);",
            r"if\((?P<list2>{IDENTIFIER})\.length===0\|\|(?P<gate>{IDENTIFIER})\(\){after_gate}\)return (?P<args2>{IDENTIFIER});"
        ),
        IDENTIFIER = IDENTIFIER,
        after_gate = after_gate,
    ))
    .expect("argument filter regex is valid")
}

static ARGV_FILTER: LazyLock<Regex> = LazyLock::new(|| argv_filter(""));
static ARGV_FILTER_RELEASED: LazyLock<Regex> = LazyLock::new(|| argv_filter(r"\|\|true"));
/// The renderer window is created from a configuration object whose first
/// property is `state`. These are VS Code's own names and survive minification.
static WINDOW_STATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"createInstance\((?P<service>{IDENTIFIER}),\{{state:"
    ))
    .expect("window state regex is valid")
});

#[derive(Debug, Clone, Serialize)]
pub struct CursorPatchStatus {
    /// Cursor's `resources/app` directory was found.
    pub supported: bool,
    pub version: Option<String>,
    pub main_js: Option<String>,
    /// Both edits are in place.
    pub applied: bool,
    /// The build can be patched but is not.
    pub needs_patch: bool,
    /// Why the build cannot be patched, or why it could not be read.
    pub error: Option<String>,
}

impl CursorPatchStatus {
    /// The status of an installation that could not be inspected, with `reason`.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            supported: false,
            version: None,
            main_js: None,
            applied: false,
            needs_patch: false,
            error: Some(reason.into()),
        }
    }
}

/// Cursor's files on this machine. Tests point both at a temporary home so the
/// real installation is never changed.
#[derive(Clone)]
pub struct CursorInstall {
    /// Cursor's `resources/app` directory; `None` when Cursor is not installed.
    resources: Option<PathBuf>,
    /// The user's home, where `.cursor/argv.json` lives.
    home: Option<PathBuf>,
    /// The last inspection, reused while `main.js` keeps its size and
    /// modification time. The desktop status poll asks on every refresh, and
    /// reading the whole bundle stalls a worker thread for tens of
    /// milliseconds.
    inspected: Arc<Mutex<Option<Inspection>>>,
}

#[derive(Clone)]
struct Inspection {
    modified: SystemTime,
    len: u64,
    status: CursorPatchStatus,
}

impl CursorInstall {
    pub fn detected() -> Self {
        Self {
            resources: resources_candidates()
                .into_iter()
                .find(|root| root.join("out/main.js").exists()),
            home: dirs::home_dir(),
            inspected: Arc::default(),
        }
    }

    /// The installation under `home`: `resources/app` and `.cursor/argv.json`.
    pub fn in_home(home: &Path) -> Self {
        Self {
            resources: Some(home.join("resources/app"))
                .filter(|root| root.join("out/main.js").exists()),
            home: Some(home.to_path_buf()),
            inspected: Arc::default(),
        }
    }

    pub fn version(&self) -> Option<String> {
        let package = self.resources.as_ref()?.join("package.json");
        let value: Value = serde_json::from_str(&fs::read_to_string(package).ok()?).ok()?;
        value.get("version")?.as_str().map(str::to_owned)
    }

    pub fn status(&self) -> CursorPatchStatus {
        let Some(main_js) = self.resources.as_ref().map(|root| root.join("out/main.js")) else {
            return CursorPatchStatus::unavailable("Cursor installation not found");
        };
        let stamp = fs::metadata(&main_js)
            .ok()
            .and_then(|metadata| Some((metadata.modified().ok()?, metadata.len())));
        if let Some((modified, len)) = &stamp {
            let inspected = self.inspected.lock();
            if let Some(cached) = inspected
                .as_ref()
                .filter(|cached| cached.modified == *modified && cached.len == *len)
            {
                return cached.status.clone();
            }
        }
        let status = self.inspect(&main_js);
        if let Some((modified, len)) = stamp {
            *self.inspected.lock() = Some(Inspection {
                modified,
                len,
                status: status.clone(),
            });
        }
        status
    }

    /// Reads `main.js` and works out the patch state of the build in it.
    fn inspect(&self, main_js: &Path) -> CursorPatchStatus {
        let mut status = CursorPatchStatus {
            supported: true,
            version: self.version(),
            main_js: Some(main_js.display().to_string()),
            applied: false,
            needs_patch: false,
            error: None,
        };
        match fs::read_to_string(main_js) {
            Ok(source) => match inspect(&source) {
                PatchState::Applied => status.applied = true,
                PatchState::Unpatched => status.needs_patch = true,
                PatchState::Unrecognized(reasons) => {
                    status.error = Some(format!(
                        "Cursor {}: the routing fix cannot be applied ({reasons})",
                        status.version.as_deref().unwrap_or("unknown")
                    ))
                }
            },
            Err(error) => {
                status.error = Some(format!("cannot read {}: {error}", main_js.display()))
            }
        }
        status
    }

    pub fn apply(&self) -> Result<CursorPatchStatus> {
        let (main_js, source) = self.read_source()?;
        let patched = patch_source(&source)?;
        if patched == source {
            return Ok(self.status());
        }
        write_atomically(&main_js, &patched)?;
        Ok(self.status())
    }

    pub fn unpatch(&self) -> Result<CursorPatchStatus> {
        let Ok((main_js, source)) = self.read_source() else {
            return Ok(self.status());
        };
        let restored = unpatch_source(&source);
        if restored == source {
            return Ok(self.status());
        }
        write_atomically(&main_js, &restored)?;
        Ok(self.status())
    }

    pub fn apply_elevated(&self) -> Result<CursorPatchStatus> {
        let current = self.status();
        if !current.supported || current.applied {
            return Ok(current);
        }
        if let Some(error) = current.error {
            return Err(Error::Config(error));
        }
        let executable = std::env::current_exe().map_err(|error| {
            Error::Config(format!("cannot resolve current executable: {error}"))
        })?;
        let status_code = elevate(&executable, "--patch-cursor")?;
        let after = self.status();
        if !after.applied {
            return Err(Error::Config(match &after.error {
                Some(error) => format!("Cursor patch did not apply: {error}"),
                None => format!(
                    "Cursor patch did not apply (elevated command exited with {status_code})"
                ),
            }));
        }
        Ok(after)
    }

    pub fn unpatch_elevated(&self) -> Result<CursorPatchStatus> {
        let clean = self
            .read_source()
            .map(|(_, source)| !is_patched(&source))
            .unwrap_or(true);
        if clean {
            return Ok(self.status());
        }
        let executable = std::env::current_exe().map_err(|error| {
            Error::Config(format!("cannot resolve current executable: {error}"))
        })?;
        let status_code = elevate(&executable, "--unpatch-cursor")?;
        let after = self.status();
        if self
            .read_source()
            .is_ok_and(|(_, source)| is_patched(&source))
        {
            return Err(Error::Config(format!(
                "Cursor patch was not removed (elevated command exited with {status_code})"
            )));
        }
        Ok(after)
    }

    /// 双击图标启动 Cursor 时没有命令行参数，`test-backend-url` 只能靠 argv.json
    /// 持久携带；放行后的过滤器不会清除该键。
    pub fn write_argv_entry(&self, service_url: &str) -> Result<()> {
        let path = self.argv_json_path()?;
        let source = fs::read_to_string(&path).unwrap_or_else(|_| "{}".into());
        let mut parsed: Value = json5::from_str(&source)
            .map_err(|error| Error::Config(format!("cannot parse {}: {error}", path.display())))?;
        parsed
            .as_object_mut()
            .ok_or_else(|| Error::Config(format!("{} is not an object", path.display())))?
            .insert("test-backend-url".into(), Value::String(service_url.into()));
        write_atomically(&path, &serde_json::to_string_pretty(&parsed)?)
    }

    pub fn remove_argv_entry(&self) -> Result<()> {
        let path = self.argv_json_path()?;
        if !path.exists() {
            return Ok(());
        }
        let mut parsed: Value = json5::from_str(&fs::read_to_string(&path)?)
            .map_err(|error| Error::Config(format!("cannot parse {}: {error}", path.display())))?;
        parsed
            .as_object_mut()
            .ok_or_else(|| Error::Config(format!("{} is not an object", path.display())))?
            .remove("test-backend-url");
        write_atomically(&path, &serde_json::to_string_pretty(&parsed)?)
    }

    fn argv_json_path(&self) -> Result<PathBuf> {
        let home = self
            .home
            .as_deref()
            .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
        Ok(home.join(".cursor/argv.json"))
    }

    fn read_source(&self) -> Result<(PathBuf, String)> {
        let main_js = self
            .resources
            .as_deref()
            .map(|root| root.join("out/main.js"))
            .ok_or_else(|| Error::Config("Cursor installation not found".into()))?;
        let source = fs::read_to_string(&main_js).map_err(|error| {
            Error::Config(format!("cannot read {}: {error}", main_js.display()))
        })?;
        Ok((main_js, source))
    }
}

enum PatchState {
    Applied,
    /// Both anchors are present and at least one edit is missing.
    Unpatched,
    /// An anchor is missing or ambiguous; carries the reasons.
    Unrecognized(String),
}

fn inspect(source: &str) -> PatchState {
    let injected = source.contains(INJECTED_KEY);
    let filter = filter(source);
    if injected && matches!(filter, Filter::Released) {
        return PatchState::Applied;
    }
    // Each missing edit still needs its anchor in this build.
    let mut missing = Vec::new();
    if !injected {
        if let Err(error) = single(&WINDOW_STATE, source, WINDOW_CONFIGURATION) {
            missing.push(reason(&error));
        }
    }
    if let Filter::Unrecognized(why) = &filter {
        missing.push(why.clone());
    }
    if missing.is_empty() {
        PatchState::Unpatched
    } else {
        PatchState::Unrecognized(missing.join("; "))
    }
}

/// Whether any part of the patch is left in `source`.
fn is_patched(source: &str) -> bool {
    source.contains(INJECTED_KEY) || single(&ARGV_FILTER_RELEASED, source, ARGUMENT_FILTER).is_ok()
}

fn patch_source(source: &str) -> Result<String> {
    let released = release_argv_filter(source)?;
    if released.contains(INJECTED_KEY) {
        return Ok(released);
    }
    inject_window_argument(&released)
}

fn release_argv_filter(source: &str) -> Result<String> {
    if matches!(filter(source), Filter::Released) {
        return Ok(source.to_owned());
    }
    let captures = single(&ARGV_FILTER, source, ARGUMENT_FILTER)?;
    let at = gate_end(&captures);
    Ok(splice(source, at, at, "||true"))
}

/// Puts the property first inside the window configuration object. Inserting
/// before the first property keeps the edit independent of the values that
/// follow it.
fn inject_window_argument(source: &str) -> Result<String> {
    let window = single(&WINDOW_STATE, source, WINDOW_CONFIGURATION)?;
    let at = window
        .get(0)
        .expect("a match always spans the pattern")
        .end()
        - "state:".len();
    debug_assert!(source[..at].ends_with('{'));
    Ok(splice(source, at, at, INJECTED_KEY))
}

/// Removes both edits, whatever combination of them is present.
fn unpatch_source(source: &str) -> String {
    let key_removed = source.replacen(INJECTED_KEY, "", 1);
    let gates = matches(&ARGV_FILTER_RELEASED, &key_removed)
        .map(|captures| gate_end(&captures))
        .collect::<Vec<_>>();
    // From the end so the offsets before each removal stay valid.
    gates.into_iter().rev().fold(key_removed, |restored, at| {
        splice(&restored, at, at + "||true".len(), "")
    })
}

enum Filter {
    /// The gate is still intact.
    Original,
    /// The gate reads `|| true`.
    Released,
    /// No unambiguous match in either form; carries the reason.
    Unrecognized(String),
}

fn filter(source: &str) -> Filter {
    if single(&ARGV_FILTER_RELEASED, source, ARGUMENT_FILTER).is_ok() {
        return Filter::Released;
    }
    match single(&ARGV_FILTER, source, ARGUMENT_FILTER) {
        Ok(_) => Filter::Original,
        Err(error) => Filter::Unrecognized(reason(&error)),
    }
}

/// The filter is only recognised when its identifiers agree: the length that
/// is checked belongs to the filtered list, the key indexes the arguments that
/// are returned. A lookalike elsewhere in the bundle does not qualify.
fn consistent(captures: &Captures<'_>) -> bool {
    [("list", "list2"), ("key", "key2"), ("args", "args2")]
        .iter()
        .all(|&(first, second)| {
            captures.name(first).map(|found| found.as_str())
                == captures.name(second).map(|found| found.as_str())
        })
}

fn matches<'a>(pattern: &'a Regex, source: &'a str) -> impl Iterator<Item = Captures<'a>> + 'a {
    pattern
        .captures_iter(source)
        .filter(|captures| consistent(captures))
}

/// The one structurally valid match of `pattern`. A build with none cannot be
/// patched; a build with several must not be guessed apart. Named groups a
/// pattern does not have compare equal and never disqualify a match.
fn single<'a>(pattern: &'a Regex, source: &'a str, anchor: &str) -> Result<Captures<'a>> {
    let mut found = matches(pattern, source);
    let Some(only) = found.next() else {
        return Err(Error::Config(format!("the {anchor} was not found")));
    };
    if found.next().is_some() {
        return Err(Error::Config(format!("more than one {anchor} was found")));
    }
    Ok(only)
}

/// The message of an error, without its kind.
fn reason(error: &Error) -> String {
    match error {
        Error::Config(message) => message.clone(),
        error => error.to_string(),
    }
}

/// End of the gate call, where `||true` is inserted or removed.
fn gate_end(captures: &Captures<'_>) -> usize {
    captures
        .name("gate")
        .map(|gate| gate.end())
        .expect("the gate group always matches")
        + "()".len()
}

/// `source` with the byte range `start..end` replaced by `replacement`.
fn splice(source: &str, start: usize, end: usize, replacement: &str) -> String {
    let mut spliced = String::with_capacity(source.len() - (end - start) + replacement.len());
    spliced.push_str(&source[..start]);
    spliced.push_str(replacement);
    spliced.push_str(&source[end..]);
    spliced
}

fn elevate(executable: &Path, argument: &str) -> Result<i32> {
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut command = Command::new("pkexec");
        command.arg(executable).arg(argument);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let escaped = executable.display().to_string().replace('"', "\\\"");
        let mut command = Command::new("osascript");
        command.args([
            "-e",
            &format!("do shell script \"'{escaped}' {argument}\" with administrator privileges"),
        ]);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let escaped = executable.display().to_string().replace('\'', "''");
        let mut command = Command::new("powershell");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "Start-Process -FilePath '{escaped}' -ArgumentList '{argument}' -Verb RunAs -Wait"
            ),
        ]);
        command
    };
    let status = command
        .status()
        .map_err(|error| Error::Config(format!("cannot start privilege prompt: {error}")))?;
    Ok(status.code().unwrap_or(-1))
}

fn write_atomically(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = PathBuf::from(format!("{}.grok-build-byok.tmp", path.display()));
    fs::write(&temporary, contents)
        .map_err(|error| Error::Config(format!("cannot write {}: {error}", temporary.display())))?;
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        Error::Config(format!("cannot replace {}: {error}", path.display()))
    })
}

#[cfg(target_os = "linux")]
fn resources_candidates() -> Vec<PathBuf> {
    [
        "/usr/share/cursor/resources/app",
        "/opt/Cursor/resources/app",
        "/opt/cursor/resources/app",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect()
}

#[cfg(target_os = "macos")]
fn resources_candidates() -> Vec<PathBuf> {
    vec![PathBuf::from(
        "/Applications/Cursor.app/Contents/Resources/app",
    )]
}

#[cfg(target_os = "windows")]
fn resources_candidates() -> Vec<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|local| {
            vec![
                local.join("Programs/cursor/resources/app"),
                local.join("Programs/Cursor/resources/app"),
            ]
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW_SOURCE: &str = concat!(
        "const T=a=this.instantiationService.createInstance(aI,{state:g,",
        "extensionDevelopmentPath:h.extensionDevelopmentPath,isExtensionTestHost:!!h.extensionTestsPath});"
    );
    /// The filter with identifiers no released build uses.
    const FILTER_SOURCE: &str = concat!(
        "function keep(e,t,n){const kept=known.filter(name=>e[name]!==void 0);",
        "if(kept.length===0||frozen())return e;const i={...e};return i}"
    );
    /// Cursor 3.33 releases the filter itself; only the window edit is missing.
    const FILTER_RELEASED_SOURCE: &str = concat!(
        "function uae(e,t,n){const r=dae.filter(s=>e[s]!==void 0);",
        "if(r.length===0||t()||true)return e;",
        "const i={...e};for(const s of r)Reflect.deleteProperty(i,s),n(s);return i}"
    );
    /// Has the shape of the filter but checks the length of another list.
    const LOOKALIKE: &str =
        "const kept=known.filter(name=>e[name]!==void 0);if(other.length===0||frozen())return e;";

    /// A Cursor installation under a temporary home.
    struct Fixture {
        home: tempfile::TempDir,
        cursor: CursorInstall,
    }

    fn install(main_js: &str) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let app = home.path().join("resources/app");
        fs::create_dir_all(app.join("out")).unwrap();
        fs::write(app.join("out/main.js"), main_js).unwrap();
        fs::write(app.join("package.json"), r#"{"version":"3.32.99"}"#).unwrap();
        let cursor = CursorInstall::in_home(home.path());
        Fixture { home, cursor }
    }

    /// A build that got the window edit but not the filter edit.
    fn half_patched(rest: &str) -> String {
        format!("{WINDOW_SOURCE}{rest}").replacen(
            "{state:g,",
            &format!("{{state:g,{INJECTED_KEY}"),
            1,
        )
    }

    impl Fixture {
        fn source(&self) -> String {
            fs::read_to_string(self.home.path().join("resources/app/out/main.js")).unwrap()
        }
    }

    #[test]
    fn applies_to_builds_with_unseen_identifiers() {
        let fixture = install(&format!("{WINDOW_SOURCE}{FILTER_SOURCE}"));
        let before = fixture.cursor.status();
        assert!(
            !before.applied && before.needs_patch && before.error.is_none(),
            "{before:?}"
        );

        let after = fixture.cursor.apply().unwrap();
        assert!(after.applied && !after.needs_patch, "{after:?}");
        assert_eq!(after.version.as_deref(), Some("3.32.99"));
        let patched = fixture.source();
        assert!(patched.contains(&format!("createInstance(aI,{{{INJECTED_KEY}state:g,")));
        assert!(patched.contains("if(kept.length===0||frozen()||true)return e;"));
        assert_eq!(patched.matches(INJECTED_KEY).count(), 1);
    }

    #[test]
    fn applies_to_a_build_that_already_releases_the_filter() {
        let fixture = install(&format!("{WINDOW_SOURCE}{FILTER_RELEASED_SOURCE}"));
        let before = fixture.cursor.status();
        assert!(
            !before.applied && before.needs_patch && before.error.is_none(),
            "{before:?}"
        );

        let after = fixture.cursor.apply().unwrap();
        assert!(after.applied && !after.needs_patch, "{after:?}");
        let patched = fixture.source();
        assert!(patched.contains(&format!("createInstance(aI,{{{INJECTED_KEY}state:g,")));
        assert!(patched.contains("if(r.length===0||t()||true)return e;"));
        assert_eq!(patched.matches(INJECTED_KEY).count(), 1);
    }

    #[test]
    fn apply_is_idempotent() {
        let fixture = install(&format!("{WINDOW_SOURCE}{FILTER_SOURCE}"));
        fixture.cursor.apply().unwrap();
        let once = fixture.source();
        assert!(fixture.cursor.apply().unwrap().applied);
        assert_eq!(fixture.source(), once);
    }

    #[test]
    fn unpatch_restores_the_original_file() {
        let original = format!("{WINDOW_SOURCE}{FILTER_SOURCE}");
        let fixture = install(&original);
        fixture.cursor.apply().unwrap();

        let after = fixture.cursor.unpatch().unwrap();
        assert!(!after.applied && after.needs_patch, "{after:?}");
        assert_eq!(fixture.source(), original);
    }

    #[test]
    fn finishes_a_build_that_only_got_the_window_edit() {
        let fixture = install(&half_patched(FILTER_SOURCE));
        let status = fixture.cursor.status();
        assert!(!status.applied && status.needs_patch, "{status:?}");

        assert!(fixture.cursor.apply().unwrap().applied);
        assert!(fixture.source().contains("frozen()||true)return e;"));
        assert_eq!(fixture.source().matches(INJECTED_KEY).count(), 1);
        fixture.cursor.unpatch().unwrap();
        assert_eq!(fixture.source(), format!("{WINDOW_SOURCE}{FILTER_SOURCE}"));
    }

    #[test]
    fn removes_the_window_edit_from_a_build_that_has_no_filter() {
        let fixture = install(&half_patched(LOOKALIKE));
        let status = fixture.cursor.status();
        assert!(!status.applied && !status.needs_patch, "{status:?}");

        fixture.cursor.unpatch().unwrap();
        assert_eq!(fixture.source(), format!("{WINDOW_SOURCE}{LOOKALIKE}"));
    }

    #[test]
    fn reports_a_build_that_lost_an_anchor() {
        let fixture = install(WINDOW_SOURCE);
        let status = fixture.cursor.status();
        assert!(!status.applied && !status.needs_patch, "{status:?}");
        assert_eq!(
            status.error.as_deref(),
            Some(
                "Cursor 3.32.99: the routing fix cannot be applied \
                 (the command-line argument filter was not found)"
            )
        );
        assert!(fixture.cursor.apply().is_err());
        assert!(fixture.cursor.apply_elevated().is_err());
        assert_eq!(fixture.source(), WINDOW_SOURCE);

        let bare = install("console.log(1)");
        let status = bare.cursor.status();
        assert!(
            status.error.as_deref().is_some_and(|error| {
                error.contains("the window configuration object was not found")
            }),
            "{status:?}"
        );
    }

    #[test]
    fn refuses_to_guess_between_two_filters() {
        let source = format!("{WINDOW_SOURCE}{FILTER_SOURCE}{FILTER_SOURCE}");
        let fixture = install(&source);
        let status = fixture.cursor.status();
        assert!(
            status.error.as_deref().is_some_and(|error| {
                error.contains("more than one command-line argument filter was found")
            }),
            "{status:?}"
        );
        assert!(!status.needs_patch);
        assert!(fixture.cursor.apply().is_err());
        assert_eq!(fixture.source(), source);
    }

    #[test]
    fn ignores_a_lookalike_statement() {
        let fixture = install(&format!("{WINDOW_SOURCE}{LOOKALIKE}"));
        let status = fixture.cursor.status();
        assert!(
            status.error.as_deref().is_some_and(|error| {
                error.contains("the command-line argument filter was not found")
            }),
            "{status:?}"
        );
        assert!(!status.needs_patch);
    }

    #[test]
    fn status_is_reused_while_main_js_is_unchanged() {
        let original = format!("{WINDOW_SOURCE}{FILTER_SOURCE}");
        let fixture = install(&original);
        assert!(fixture.cursor.apply().unwrap().applied);

        // The cached answer survives the bundle becoming unreadable.
        let main_js = fixture.home.path().join("resources/app/out/main.js");
        let permissions = fs::metadata(&main_js).unwrap().permissions();
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = permissions;
            permissions.set_mode(0o000);
            permissions
        };
        fs::set_permissions(&main_js, permissions.clone()).unwrap();
        assert!(fixture.cursor.status().applied);

        // A changed bundle is inspected again.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = permissions;
            permissions.set_mode(0o644);
            fs::set_permissions(&main_js, permissions).unwrap();
        }
        #[cfg(not(unix))]
        fs::set_permissions(&main_js, permissions).unwrap();
        fs::write(&main_js, &original).unwrap();
        let status = fixture.cursor.status();
        assert!(!status.applied && status.needs_patch, "{status:?}");
    }

    #[test]
    fn missing_installation_is_reported_not_patched() {
        let home = tempfile::tempdir().unwrap();
        let cursor = CursorInstall::in_home(home.path());
        let status = cursor.status();
        assert!(
            !status.supported && !status.applied && !status.needs_patch,
            "{status:?}"
        );
        assert_eq!(
            status.error.as_deref(),
            Some("Cursor installation not found")
        );
        assert!(cursor.apply().is_err());
    }

    #[test]
    fn argv_entry_is_added_and_removed_without_touching_other_switches() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join(".cursor")).unwrap();
        let path = home.path().join(".cursor/argv.json");
        fs::write(
            &path,
            "// This file was generated by an application.\n{\"enable-crash-reporter\": true}\n",
        )
        .unwrap();
        let cursor = CursorInstall::in_home(home.path());

        cursor.write_argv_entry("http://127.0.0.1:16605").unwrap();
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed["test-backend-url"], "http://127.0.0.1:16605");
        assert_eq!(parsed["enable-crash-reporter"], true);

        cursor.remove_argv_entry().unwrap();
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed.get("test-backend-url"), None);
        assert_eq!(parsed["enable-crash-reporter"], true);
    }
}
