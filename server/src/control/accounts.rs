//! Implements Cursor account management endpoints.
use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};

use crate::{
    local_app::account::{self, SignIn},
    store::{LocalCursorAccount, SavedCursorAccount},
    Error, Result,
};

use super::ControlService;

#[derive(Serialize)]
pub struct SavedAccountView {
    account_id: String,
    display_name: String,
    email: String,
    avatar_url: Option<String>,
    created_at_ms: i64,
    last_used_at_ms: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveAccount {
    Local,
    Official,
    SignedOut,
}

#[derive(Serialize)]
pub struct AccountsView {
    local: LocalCursorAccount,
    official: Vec<SavedAccountView>,
    active: ActiveAccount,
    /// The saved account currently signed in, when `active` is `official`.
    active_account_id: Option<String>,
}

#[derive(Deserialize)]
pub struct LocalAccountInput {
    display_name: String,
    email: String,
    #[serde(default)]
    avatar_url: Option<String>,
}

pub async fn list(State(service): State<ControlService>) -> Result<Json<AccountsView>> {
    Ok(Json(accounts_view(&service).await?))
}

pub async fn update_local(
    State(service): State<ControlService>,
    Json(input): Json<LocalAccountInput>,
) -> Result<Json<AccountsView>> {
    let display_name = input.display_name.trim();
    if display_name.is_empty() || display_name.chars().count() > 80 {
        return Err(Error::Protocol("显示名称需为 1-80 个字符".into()));
    }
    let email = input.email.trim();
    if email.is_empty() || !email.contains('@') || email.chars().count() > 160 {
        return Err(Error::Protocol("请输入有效的邮箱地址".into()));
    }
    let avatar_url = input
        .avatar_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string);
    if let Some(url) = &avatar_url {
        let supported = url.starts_with("https://")
            || url.starts_with("http://")
            || url.starts_with("data:image/");
        if !supported {
            return Err(Error::Protocol(
                "头像需为 http(s) 或 data:image 链接".into(),
            ));
        }
    }
    let profile = LocalCursorAccount {
        display_name: display_name.to_string(),
        email: email.to_string(),
        avatar_url,
    };
    let store = service.store();
    store.set_local_cursor_account(&profile).await?;
    // The Cursor process reads its account from the state database, so an
    // active local session is rewritten to match the new profile; a signed-out
    // client also gets the local account back.
    let path = account::state_db_path()?;
    match account::read_sign_in(&path).await? {
        SignIn::Local => account::activate_local(&path, &profile).await?,
        SignIn::SignedOut => account::inject_if_missing(&path, &profile).await?,
        SignIn::Official(_) => {}
    }
    Ok(Json(accounts_view(&service).await?))
}

pub async fn capture(State(service): State<ControlService>) -> Result<Json<AccountsView>> {
    let path = account::state_db_path()?;
    let SignIn::Official(official) = account::read_sign_in(&path).await? else {
        return Err(Error::Protocol(
            "当前未登录官方账号：先在 Cursor 中登录，再保存这个账号".into(),
        ));
    };
    if official.email.trim().is_empty() || official.access_token.trim().is_empty() {
        return Err(Error::Protocol(
            "Cursor 尚未写入完整的账号信息，稍后重试".into(),
        ));
    }
    let display_name = if official.display_name.trim().is_empty() {
        official.email.clone()
    } else {
        official.display_name
    };
    service
        .store()
        .save_cursor_account(&SavedCursorAccount {
            account_id: official.account_id,
            display_name,
            email: official.email,
            avatar_url: official.avatar_url,
            access_token: official.access_token,
            refresh_token: official.refresh_token,
            sign_up_type: official.sign_up_type,
            scoped_profile: official.scoped_profile,
            created_at_ms: crate::store::now_ms(),
            last_used_at_ms: crate::store::now_ms(),
        })
        .await?;
    Ok(Json(accounts_view(&service).await?))
}

pub async fn activate(
    State(service): State<ControlService>,
    Path(account_id): Path<String>,
) -> Result<Json<AccountsView>> {
    let store = service.store();
    let account = store
        .cursor_account(&account_id)
        .await?
        .ok_or_else(|| Error::Protocol("没有保存该账号".into()))?;
    let path = account::state_db_path()?;
    account::activate_official(&path, &account).await?;
    store.touch_cursor_account(&account_id).await?;
    Ok(Json(accounts_view(&service).await?))
}

pub async fn activate_local(State(service): State<ControlService>) -> Result<Json<AccountsView>> {
    let store = service.store();
    let profile = store.local_cursor_account().await?;
    let path = account::state_db_path()?;
    account::activate_local(&path, &profile).await?;
    Ok(Json(accounts_view(&service).await?))
}

pub async fn delete(
    State(service): State<ControlService>,
    Path(account_id): Path<String>,
) -> Result<Json<AccountsView>> {
    if !service.store().delete_cursor_account(&account_id).await? {
        return Err(Error::Protocol("没有保存该账号".into()));
    }
    Ok(Json(accounts_view(&service).await?))
}

async fn accounts_view(service: &ControlService) -> Result<AccountsView> {
    let store = service.store();
    let local = store.local_cursor_account().await?;
    let official = store
        .cursor_accounts()
        .await?
        .into_iter()
        .map(|account| SavedAccountView {
            account_id: account.account_id,
            display_name: account.display_name,
            email: account.email,
            avatar_url: account.avatar_url,
            created_at_ms: account.created_at_ms,
            last_used_at_ms: account.last_used_at_ms,
        })
        .collect();
    let sign_in = account::read_sign_in(&account::state_db_path()?).await?;
    let (active, active_account_id) = match sign_in {
        SignIn::Local => (ActiveAccount::Local, None),
        SignIn::Official(official) => (ActiveAccount::Official, Some(official.account_id)),
        SignIn::SignedOut => (ActiveAccount::SignedOut, None),
    };
    Ok(AccountsView {
        local,
        official,
        active,
        active_account_id,
    })
}
