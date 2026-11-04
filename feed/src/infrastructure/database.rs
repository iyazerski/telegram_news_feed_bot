use anyhow::Result;
use common::database::connect_lazy;
use common::settings::{self, AppSettings};
use sqlx::Row;
use sqlx::postgres::PgPool;

use crate::domain::posts::SourceChannel;
use crate::use_cases::forward_posts::FeedStore;

// One loop does one thing at a time; the second connection only covers a reconnect.
const MAX_CONNECTIONS: u32 = 2;

/// Channel subscriptions, their cursors, and feed settings in the shared Postgres database.
#[derive(Debug)]
pub struct PostgresFeedStore {
    pool: PgPool,
}

impl PostgresFeedStore {
    /// Create a store over a lazily connected pool, so the service starts while the database is down.
    pub fn connect_lazy(database_url: &str) -> Result<Self> {
        Ok(Self { pool: connect_lazy(database_url, MAX_CONNECTIONS)? })
    }
}

impl FeedStore for PostgresFeedStore {
    async fn load_settings(&self) -> Result<AppSettings> {
        settings::load(&self.pool).await
    }

    async fn list_active_channels(&self, after: &str, limit: usize) -> Result<Vec<SourceChannel>> {
        let rows = sqlx::query(
            "SELECT username, last_committed_message_id FROM source_channel \
             WHERE active AND username > $1 ORDER BY username LIMIT $2",
        )
        .bind(after)
        .bind(i64::try_from(limit)?)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| SourceChannel {
                username: row.get("username"),
                last_committed_message_id: row.get("last_committed_message_id"),
            })
            .collect())
    }

    async fn commit_post(&self, source_channel: &str, message_id: i32) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE source_channel SET last_committed_message_id = $2, updated_at = now() \
             WHERE username = $1 AND active AND last_committed_message_id < $2",
        )
        .bind(source_channel)
        .bind(message_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}
