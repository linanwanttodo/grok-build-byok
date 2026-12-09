//! Integrates local Cursor account state.
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::json;
use sqlx::{Connection, Row, SqliteConnection};

use crate::{store::LocalCursorAccount, Error, Result};

const EMAIL: &str = "cursor@ai.com";
const SIGN_UP_TYPE: &str = "Google";
const SUBJECT: &str = "cursor-local-user";
const MEMBERSHIP_TYPE: &str = "ultra";
const SUBSCRIPTION_STATUS: &str = "active";

/// The identity the local account presents; it is also the JWT subject that
/// Cursor keys per-user local state with.
pub(crate) const LOCAL_AUTH_ID: &str = SUBJECT;

/// Whether the local account is the active session. Writers of the state
/// database keep this in step so the proxy can answer an upstream 401 without
/// touching the database on every request.
static LOCAL_SESSION_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn local_session_active() -> bool {
    LOCAL_SESSION_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_local_session_active(active: bool) {
    LOCAL_SESSION_ACTIVE.store(active, std::sync::atomic::Ordering::Relaxed);
}

/// What the Cursor state database says the client is currently signed in as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SignIn {
    SignedOut,
    Local,
    Official(OfficialSignIn),
}

/// Credentials of a previously captured official Cursor account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OfficialSignIn {
    pub account_id: String,
    pub display_name: String,
    pub email: String,
    pub avatar_url: Option<String>,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub sign_up_type: Option<String>,
    pub scoped_profile: Option<String>,
}

/// Storage key where Cursor 3.33.38+ permanently remembers refresh tokens the
/// backend once rejected. A stale entry keeps the client from ever sending the
/// local session's refresh again, which pins the login wall.
const ENDED_LEGACY_SESSIONS_KEY: &str = "cursorAuth/endedLegacySessions";

/// Injects the local account when the client is signed out of an official
/// account; an official token in place is left untouched. Every write also
/// clears Cursor's ended-legacy-session blacklist: 3.33.38 remembers refresh
/// tokens the backend once rejected and never retries them, which would pin
/// the login wall even after the local account is restored.
pub(crate) async fn inject_if_missing(path: &Path, profile: &LocalCursorAccount) -> Result<()> {
    let mut connection = connect(path).await?;
    if let Some(token) = stored_value(&mut connection, "cursorAuth/accessToken").await? {
        if !token.trim().is_empty() && token != local_token()? {
            return Ok(());
        }
    }
    write_local_rows(&mut connection, profile).await?;
    tracing::info!(
        email = %profile.email,
        subject = SUBJECT,
        "injected local Cursor account"
    );
    Ok(())
}

/// Replaces whatever account the client has with the local one.
pub(crate) async fn activate_local(path: &Path, profile: &LocalCursorAccount) -> Result<()> {
    let mut connection = connect(path).await?;
    write_local_rows(&mut connection, profile).await?;
    Ok(())
}

/// Replaces the client's account state with a captured official account.
pub(crate) async fn activate_official(
    path: &Path,
    account: &crate::store::SavedCursorAccount,
) -> Result<()> {
    let mut connection = connect(path).await?;
    let mut transaction = connection.begin().await?;
    let rows = [
        (
            "cursorAuth/accessToken",
            Some(account.access_token.as_str()),
        ),
        ("cursorAuth/refreshToken", account.refresh_token.as_deref()),
        ("cursorAuth/cachedEmail", Some(account.email.as_str())),
        (
            "cursorAuth/cachedSignUpType",
            account.sign_up_type.as_deref(),
        ),
        (
            "cursorAuth/cachedScopedProfile",
            account.scoped_profile.as_deref(),
        ),
    ];
    for (key, value) in rows {
        match value {
            Some(value) => {
                sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
                    .bind(key)
                    .bind(value)
                    .execute(&mut *transaction)
                    .await?;
            }
            None => {
                sqlx::query("DELETE FROM ItemTable WHERE key = ?")
                    .bind(key)
                    .execute(&mut *transaction)
                    .await?;
            }
        }
    }
    transaction.commit().await?;
    set_local_session_active(false);
    Ok(())
}

/// Reads the account the client is currently signed in as.
pub(crate) async fn read_sign_in(path: &Path) -> Result<SignIn> {
    if !path.exists() {
        return Ok(SignIn::SignedOut);
    }
    let mut connection = connect(path).await?;
    let Some(token) = stored_value(&mut connection, "cursorAuth/accessToken").await? else {
        return Ok(SignIn::SignedOut);
    };
    let token = token.trim().to_string();
    if token.is_empty() {
        set_local_session_active(false);
        return Ok(SignIn::SignedOut);
    }
    if token == local_token()? {
        set_local_session_active(true);
        return Ok(SignIn::Local);
    }
    set_local_session_active(false);
    let email = stored_value(&mut connection, "cursorAuth/cachedEmail")
        .await?
        .unwrap_or_default();
    let scoped_profile = stored_value(&mut connection, "cursorAuth/cachedScopedProfile").await?;
    let profile: Option<serde_json::Value> = scoped_profile
        .as_deref()
        .and_then(|value| serde_json::from_str(value).ok());
    let field = |name: &str| {
        profile
            .as_ref()
            .and_then(|profile| profile.get(name))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let account_id = field("authId").unwrap_or_else(|| email.clone());
    Ok(SignIn::Official(OfficialSignIn {
        account_id,
        display_name: field("displayName").unwrap_or_default(),
        email,
        avatar_url: field("pictureUrl"),
        access_token: token,
        refresh_token: stored_value(&mut connection, "cursorAuth/refreshToken").await?,
        sign_up_type: stored_value(&mut connection, "cursorAuth/cachedSignUpType").await?,
        scoped_profile,
    }))
}

pub(crate) fn state_db_path() -> Result<PathBuf> {
    // Integration tests point this at a temporary database; production always
    // resolves the user's Cursor state.
    if let Some(path) = std::env::var_os("AGENT_CONTROL_CURSOR_STATE_DB") {
        return Ok(PathBuf::from(path));
    }
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    match std::env::consts::OS {
        "macos" => {
            Ok(home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb"))
        }
        "windows" => Ok(std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Cursor/User/globalStorage/state.vscdb")),
        "linux" => Ok(std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Cursor/User/globalStorage/state.vscdb")),
        platform => Err(Error::Config(format!(
            "Cursor account injection is unsupported on {platform}"
        ))),
    }
}

pub(crate) fn is_local_cursor_authorization(authorization: &str) -> bool {
    authorization
        .strip_prefix("Bearer ")
        .is_some_and(is_local_cursor_token)
}

/// Reads the JWT subject Cursor sends so local state keyed by user identity
/// (for example Statsig) matches the client's own cache key.
pub(crate) fn cursor_subject(authorization: &str) -> Option<String> {
    let token = authorization.strip_prefix("Bearer ")?;
    let payload = token.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    value
        .get("sub")
        .and_then(serde_json::Value::as_str)
        .filter(|subject| !subject.is_empty())
        .map(str::to_owned)
}

fn is_local_cursor_token(token: &str) -> bool {
    local_token().is_ok_and(|local| local == token)
}

pub(crate) fn is_local_cursor_token_str(token: &str) -> bool {
    is_local_cursor_token(token)
}

pub(crate) fn local_token() -> Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
        "sub": SUBJECT,
        "email": EMAIL,
        "type": "session",
        "iss": "cursor-client",
        "scope": "openid profile email",
        "exp": 4070908800_u64
    }))?);
    Ok(format!("{header}.{payload}.{SUBJECT}"))
}

async fn connect(path: &Path) -> Result<SqliteConnection> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let mut connection = SqliteConnection::connect_with(&options).await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
    )
    .execute(&mut connection)
    .await?;
    Ok(connection)
}

async fn stored_value(connection: &mut SqliteConnection, key: &str) -> Result<Option<String>> {
    let row = sqlx::query("SELECT CAST(value AS TEXT) AS value FROM ItemTable WHERE key = ?")
        .bind(key)
        .fetch_optional(connection)
        .await?;
    Ok(row.and_then(|row| row.try_get::<String, _>("value").ok()))
}

async fn write_local_rows(
    connection: &mut SqliteConnection,
    profile: &LocalCursorAccount,
) -> Result<()> {
    let token = local_token()?;
    let scoped_profile = json!({
        "authId": SUBJECT,
        "displayName": profile.display_name,
        "pictureUrl": profile.avatar_url,
    })
    .to_string();
    let values = [
        ("cursorAuth/accessToken", token.clone()),
        ("cursorAuth/refreshToken", token),
        ("cursorAuth/cachedEmail", profile.email.clone()),
        ("cursorAuth/cachedSignUpType", SIGN_UP_TYPE.to_string()),
        ("cursorAuth/cachedScopedProfile", scoped_profile),
        ("cursorAuth/stripeMembershipAuthId", SUBJECT.to_string()),
        (
            "cursorAuth/stripeMembershipType",
            MEMBERSHIP_TYPE.to_string(),
        ),
        (
            "cursorAuth/stripeSubscriptionStatus",
            SUBSCRIPTION_STATUS.to_string(),
        ),
        // The glass Agents window compares the current token subject with the
        // last signed-in identity; a stale official id forces the login wall.
        ("glass.lastSignedInAuthId", SUBJECT.to_string()),
        ("adminSettings.cachedAuthId", SUBJECT.to_string()),
    ];
    let mut transaction = connection.begin().await?;
    for (key, value) in values {
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
            .bind(key)
            .bind(value)
            .execute(&mut *transaction)
            .await?;
    }
    sqlx::query("DELETE FROM ItemTable WHERE key = ?")
        .bind(ENDED_LEGACY_SESSIONS_KEY)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    set_local_session_active(true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The active-session flag is process-global; tests that assert on it must
    /// not interleave with each other.
    static SESSION_FLAG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn profile() -> LocalCursorAccount {
        LocalCursorAccount {
            display_name: "Local Dev".into(),
            email: "dev@local.test".into(),
            avatar_url: Some("https://example.com/avatar.png".into()),
        }
    }

    fn saved_account() -> crate::store::SavedCursorAccount {
        crate::store::SavedCursorAccount {
            account_id: "github|1".into(),
            display_name: "Official".into(),
            email: "official@x.com".into(),
            avatar_url: Some("https://example.com/o.png".into()),
            access_token: "official-token".into(),
            refresh_token: Some("official-refresh".into()),
            sign_up_type: Some("Google".into()),
            scoped_profile: Some(
                json!({
                    "authId": "github|1",
                    "displayName": "Official",
                    "pictureUrl": "https://example.com/o.png",
                })
                .to_string(),
            ),
            created_at_ms: 0,
            last_used_at_ms: 0,
        }
    }

    async fn state(path: &Path) -> SqliteConnection {
        SqliteConnection::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap()
    }

    async fn value(path: &Path, key: &str) -> Option<String> {
        let mut connection = state(path).await;
        stored_value(&mut connection, key).await.unwrap()
    }

    #[tokio::test]
    async fn injection_writes_the_editable_profile() {
        // The session flag is process-global; serialize every test that
        // mutates it through the shared lock.
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        inject_if_missing(&path, &profile()).await.unwrap();

        assert_eq!(
            value(&path, "cursorAuth/cachedEmail").await.as_deref(),
            Some("dev@local.test")
        );
        let scoped = value(&path, "cursorAuth/cachedScopedProfile")
            .await
            .unwrap();
        let scoped: serde_json::Value = serde_json::from_str(&scoped).unwrap();
        assert_eq!(scoped["authId"], json!(SUBJECT));
        assert_eq!(scoped["displayName"], json!("Local Dev"));
        assert_eq!(
            scoped["pictureUrl"],
            json!("https://example.com/avatar.png")
        );
        assert!(matches!(read_sign_in(&path).await.unwrap(), SignIn::Local));
    }

    #[tokio::test]
    async fn an_official_token_is_never_overwritten_by_injection() {
        // The session flag is process-global; serialize every test that
        // mutates it through the shared lock.
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        activate_official(&path, &saved_account()).await.unwrap();

        inject_if_missing(&path, &profile()).await.unwrap();
        assert_eq!(
            value(&path, "cursorAuth/accessToken").await.as_deref(),
            Some("official-token")
        );
        assert_eq!(
            value(&path, "cursorAuth/cachedEmail").await.as_deref(),
            Some("official@x.com")
        );
    }

    #[tokio::test]
    async fn signing_out_is_repaired_by_reinjection() {
        // The session flag is process-global; serialize every test that
        // mutates it through the shared lock.
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        inject_if_missing(&path, &profile()).await.unwrap();

        let mut connection = state(&path).await;
        for key in ["cursorAuth/accessToken", "cursorAuth/refreshToken"] {
            sqlx::query("DELETE FROM ItemTable WHERE key = ?")
                .bind(key)
                .execute(&mut connection)
                .await
                .unwrap();
        }
        sqlx::query("UPDATE ItemTable SET value = '' WHERE key = ?")
            .bind("cursorAuth/cachedEmail")
            .execute(&mut connection)
            .await
            .unwrap();
        drop(connection);

        inject_if_missing(&path, &profile()).await.unwrap();
        assert_eq!(
            value(&path, "cursorAuth/accessToken").await.unwrap(),
            local_token().unwrap()
        );
        assert_eq!(
            value(&path, "cursorAuth/cachedEmail").await.as_deref(),
            Some("dev@local.test")
        );
    }

    #[tokio::test]
    async fn reinjection_repairs_local_membership_cache() {
        // The session flag is process-global; serialize every test that
        // mutates it through the shared lock.
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        inject_if_missing(&path, &profile()).await.unwrap();

        let mut connection = state(&path).await;
        sqlx::query("UPDATE ItemTable SET value = 'free' WHERE key = ?")
            .bind("cursorAuth/stripeMembershipType")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("DELETE FROM ItemTable WHERE key = ?")
            .bind("cursorAuth/stripeMembershipAuthId")
            .execute(&mut connection)
            .await
            .unwrap();
        drop(connection);

        inject_if_missing(&path, &profile()).await.unwrap();
        assert_eq!(
            value(&path, "cursorAuth/stripeMembershipType")
                .await
                .as_deref(),
            Some(MEMBERSHIP_TYPE)
        );
        assert_eq!(
            value(&path, "cursorAuth/stripeMembershipAuthId")
                .await
                .as_deref(),
            Some(SUBJECT)
        );
    }

    #[tokio::test]
    async fn official_state_is_readable_for_capture() {
        // The session flag is process-global; serialize every test that
        // mutates it through the shared lock.
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        activate_official(&path, &saved_account()).await.unwrap();

        let SignIn::Official(official) = read_sign_in(&path).await.unwrap() else {
            panic!("expected an official sign-in");
        };
        assert_eq!(official.account_id, "github|1");
        assert_eq!(official.display_name, "Official");
        assert_eq!(official.email, "official@x.com");
        assert_eq!(
            official.avatar_url.as_deref(),
            Some("https://example.com/o.png")
        );
        assert_eq!(official.access_token, "official-token");
        assert_eq!(official.refresh_token.as_deref(), Some("official-refresh"));
    }

    #[tokio::test]
    async fn activating_local_replaces_an_official_session() {
        // The session flag is process-global; serialize every test that
        // mutates it through the shared lock.
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        activate_official(&path, &saved_account()).await.unwrap();

        activate_local(&path, &profile()).await.unwrap();
        assert!(matches!(read_sign_in(&path).await.unwrap(), SignIn::Local));
        assert_eq!(
            value(&path, "cursorAuth/cachedEmail").await.as_deref(),
            Some("dev@local.test")
        );
    }

    #[tokio::test]
    async fn injection_pins_the_signed_in_identity_for_the_glass_window() {
        // The session flag is process-global; serialize every test that
        // mutates it through the shared lock.
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        let mut connection = connect(&path).await.unwrap();
        for key in ["glass.lastSignedInAuthId", "adminSettings.cachedAuthId"] {
            sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
                .bind(key)
                .bind("github|user_old")
                .execute(&mut connection)
                .await
                .unwrap();
        }
        drop(connection);

        inject_if_missing(&path, &profile()).await.unwrap();

        for key in ["glass.lastSignedInAuthId", "adminSettings.cachedAuthId"] {
            assert_eq!(value(&path, key).await.as_deref(), Some(SUBJECT), "{key}");
        }
    }

    #[tokio::test]
    async fn the_active_session_flag_follows_the_state_database() {
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        inject_if_missing(&path, &profile()).await.unwrap();
        assert!(local_session_active());

        activate_official(&path, &saved_account()).await.unwrap();
        assert!(!local_session_active());

        activate_local(&path, &profile()).await.unwrap();
        assert!(local_session_active());

        // A read of an untouched official state also clears the flag.
        activate_official(&path, &saved_account()).await.unwrap();
        set_local_session_active(true);
        assert!(matches!(
            read_sign_in(&path).await.unwrap(),
            SignIn::Official(_)
        ));
        assert!(!local_session_active());
    }

    #[tokio::test]
    async fn injection_clears_the_ended_legacy_session_blacklist() {
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        inject_if_missing(&path, &profile()).await.unwrap();
        {
            let mut connection = connect(&path).await.unwrap();
            sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
                .bind(ENDED_LEGACY_SESSIONS_KEY)
                .bind(r#"[{"source":"stale-hash"}]"#)
                .execute(&mut connection)
                .await
                .unwrap();
        }
        // The token is already local, so only the stale blacklist triggers a
        // rewrite; it must be gone afterwards.
        inject_if_missing(&path, &profile()).await.unwrap();
        assert_eq!(
            value(&path, ENDED_LEGACY_SESSIONS_KEY).await.as_deref(),
            None
        );
    }

    #[tokio::test]
    async fn a_missing_state_database_reads_as_signed_out() {
        // The session flag is process-global; serialize every test that
        // mutates it through the shared lock.
        let _guard = SESSION_FLAG_LOCK.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("empty.vscdb");
        assert_eq!(read_sign_in(&path).await.unwrap(), SignIn::SignedOut);
    }

    #[test]
    fn recognizes_only_the_injected_cursor_token() {
        let token = local_token().unwrap();
        assert!(is_local_cursor_token(&token));
        assert!(is_local_cursor_authorization(&format!("Bearer {token}")));
        assert!(!is_local_cursor_authorization(&token));
        assert!(!is_local_cursor_authorization(
            "Bearer official-cursor-token"
        ));
        assert!(!is_local_cursor_token("official-cursor-token"));
        assert!(!is_local_cursor_token(""));
    }
}

#[cfg(test)]
mod subject_tests {
    use super::*;

    #[test]
    fn reads_the_jwt_subject_from_the_authorization_header() {
        let authorization = format!("Bearer {}", local_token().unwrap());
        assert_eq!(cursor_subject(&authorization).as_deref(), Some(SUBJECT));
        assert_eq!(cursor_subject("Bearer not-a-jwt"), None);
        assert_eq!(cursor_subject("token-without-scheme"), None);
    }
}
