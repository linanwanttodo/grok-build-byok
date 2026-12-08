//! Persists Cursor accounts the user saved for switching.
use sqlx::Row;

use crate::Result;

use super::{now_ms, Store};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedCursorAccount {
    pub account_id: String,
    pub display_name: String,
    pub email: String,
    pub avatar_url: Option<String>,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub sign_up_type: Option<String>,
    pub scoped_profile: Option<String>,
    pub created_at_ms: i64,
    pub last_used_at_ms: i64,
}

impl Store {
    pub async fn cursor_accounts(&self) -> Result<Vec<SavedCursorAccount>> {
        let rows = sqlx::query(
            "SELECT account_id, display_name, email, avatar_url, access_token, refresh_token, sign_up_type, scoped_profile, created_at_ms, last_used_at_ms FROM cursor_accounts ORDER BY last_used_at_ms DESC, created_at_ms DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| SavedCursorAccount {
                account_id: row.get("account_id"),
                display_name: row.get("display_name"),
                email: row.get("email"),
                avatar_url: row.get("avatar_url"),
                access_token: row.get("access_token"),
                refresh_token: row.get("refresh_token"),
                sign_up_type: row.get("sign_up_type"),
                scoped_profile: row.get("scoped_profile"),
                created_at_ms: row.get("created_at_ms"),
                last_used_at_ms: row.get("last_used_at_ms"),
            })
            .collect())
    }

    pub async fn cursor_account(&self, account_id: &str) -> Result<Option<SavedCursorAccount>> {
        Ok(self
            .cursor_accounts()
            .await?
            .into_iter()
            .find(|account| account.account_id == account_id))
    }

    /// Saves or refreshes a captured account; the first capture time is kept.
    pub async fn save_cursor_account(&self, account: &SavedCursorAccount) -> Result<()> {
        let _write = self.writes.lock().await;
        let now = now_ms();
        sqlx::query(
            "INSERT INTO cursor_accounts(account_id, display_name, email, avatar_url, access_token, refresh_token, sign_up_type, scoped_profile, created_at_ms, last_used_at_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(account_id) DO UPDATE SET display_name = excluded.display_name, email = excluded.email, avatar_url = excluded.avatar_url, access_token = excluded.access_token, refresh_token = excluded.refresh_token, sign_up_type = excluded.sign_up_type, scoped_profile = excluded.scoped_profile, last_used_at_ms = excluded.last_used_at_ms",
        )
        .bind(&account.account_id)
        .bind(&account.display_name)
        .bind(&account.email)
        .bind(&account.avatar_url)
        .bind(&account.access_token)
        .bind(&account.refresh_token)
        .bind(&account.sign_up_type)
        .bind(&account.scoped_profile)
        .bind(account.created_at_ms.max(0))
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn touch_cursor_account(&self, account_id: &str) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query("UPDATE cursor_accounts SET last_used_at_ms = ? WHERE account_id = ?")
            .bind(now_ms())
            .bind(account_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_cursor_account(&self, account_id: &str) -> Result<bool> {
        let _write = self.writes.lock().await;
        let result = sqlx::query("DELETE FROM cursor_accounts WHERE account_id = ?")
            .bind(account_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}",
            directory.path().join("accounts.db").display()
        );
        let store = Store::connect(&url).await.unwrap();
        (directory, store)
    }

    fn account(id: &str, email: &str) -> SavedCursorAccount {
        SavedCursorAccount {
            account_id: id.into(),
            display_name: "Name".into(),
            email: email.into(),
            avatar_url: None,
            access_token: "token".into(),
            refresh_token: None,
            sign_up_type: Some("Google".into()),
            scoped_profile: None,
            created_at_ms: 1,
            last_used_at_ms: 1,
        }
    }

    #[tokio::test]
    async fn saving_the_same_account_updates_it_in_place() {
        let (_directory, store) = store().await;
        store
            .save_cursor_account(&account("github|1", "a@x.com"))
            .await
            .unwrap();
        let mut updated = account("github|1", "b@x.com");
        updated.display_name = "Renamed".into();
        store.save_cursor_account(&updated).await.unwrap();
        let accounts = store.cursor_accounts().await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].email, "b@x.com");
        assert_eq!(accounts[0].display_name, "Renamed");
    }

    #[tokio::test]
    async fn accounts_are_listed_recently_used_first() {
        let (_directory, store) = store().await;
        store
            .save_cursor_account(&account("a", "a@x.com"))
            .await
            .unwrap();
        store
            .save_cursor_account(&account("b", "b@x.com"))
            .await
            .unwrap();
        store.touch_cursor_account("a").await.unwrap();
        let accounts = store.cursor_accounts().await.unwrap();
        assert_eq!(accounts[0].account_id, "a");
        assert_eq!(accounts[1].account_id, "b");
    }

    #[tokio::test]
    async fn deleting_removes_only_the_named_account() {
        let (_directory, store) = store().await;
        store
            .save_cursor_account(&account("a", "a@x.com"))
            .await
            .unwrap();
        store
            .save_cursor_account(&account("b", "b@x.com"))
            .await
            .unwrap();
        assert!(store.delete_cursor_account("a").await.unwrap());
        assert!(!store.delete_cursor_account("a").await.unwrap());
        assert_eq!(store.cursor_accounts().await.unwrap().len(), 1);
        assert!(store.cursor_account("b").await.unwrap().is_some());
    }
}
