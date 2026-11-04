//! The `app_setting` key-value table: the bot writes the settings, and the feed reads them.

use anyhow::{Context, Result};
use sqlx::{Executor, Postgres, Row};

/// The bot chat that receives posts. The bot stores it on /start and deletes it when the chat blocks or removes the
/// bot, which pauses the feed until the next /start.
const DESTINATION_CHAT_ID_KEY: &str = "destination_chat_id";
const POLL_INTERVAL_SECONDS_KEY: &str = "poll_interval_seconds";

/// The stored app settings, each absent until it is first saved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppSettings {
    pub destination_chat_id: Option<String>,
    pub poll_interval_seconds: Option<u64>,
}

/// Load every stored app setting.
///
/// # Errors
///
/// Fails when the query fails or a stored poll interval is not a number.
pub async fn load<'e>(executor: impl Executor<'e, Database = Postgres>) -> Result<AppSettings> {
    let rows = sqlx::query("SELECT key, value FROM app_setting WHERE key = ANY($1)")
        .bind([DESTINATION_CHAT_ID_KEY, POLL_INTERVAL_SECONDS_KEY])
        .fetch_all(executor)
        .await?;
    let mut settings = AppSettings::default();
    for row in rows {
        let key: &str = row.get("key");
        let value: String = row.get("value");
        match key {
            DESTINATION_CHAT_ID_KEY => settings.destination_chat_id = Some(value),
            POLL_INTERVAL_SECONDS_KEY => {
                settings.poll_interval_seconds = Some(value.parse().context("invalid stored poll interval")?);
            }
            _ => {}
        }
    }
    Ok(settings)
}

/// Make `chat_id` the chat that receives posts.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn store_destination_chat_id<'e>(
    executor: impl Executor<'e, Database = Postgres>,
    chat_id: &str,
) -> Result<()> {
    store(executor, DESTINATION_CHAT_ID_KEY, chat_id).await
}

/// Delete the destination chat if it is `chat_id`, and return whether it was.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn delete_destination_chat_id<'e>(
    executor: impl Executor<'e, Database = Postgres>,
    chat_id: &str,
) -> Result<bool> {
    let result = sqlx::query("DELETE FROM app_setting WHERE key = $1 AND value = $2")
        .bind(DESTINATION_CHAT_ID_KEY)
        .bind(chat_id)
        .execute(executor)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Store how often the feed polls the channels.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn store_poll_interval_seconds<'e>(
    executor: impl Executor<'e, Database = Postgres>,
    seconds: u64,
) -> Result<()> {
    store(executor, POLL_INTERVAL_SECONDS_KEY, &seconds.to_string()).await
}

/// Create or replace one setting value.
async fn store<'e>(executor: impl Executor<'e, Database = Postgres>, key: &str, value: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO app_setting (key, value, updated_at) VALUES ($1, $2, now()) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()",
    )
    .bind(key)
    .bind(value)
    .execute(executor)
    .await?;
    Ok(())
}
