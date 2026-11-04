use anyhow::Result;
use common::database::connect_lazy;
use common::settings;
use sqlx::postgres::PgPool;

use crate::use_cases::manage_feed::FeedStore;

// Mini App requests can overlap with an update, so a few connections keep them from queueing.
const MAX_CONNECTIONS: u32 = 4;

/// Feed settings and channel subscriptions in the shared Postgres database. Clones share one pool.
#[derive(Debug, Clone)]
pub struct PostgresBotStore {
    pool: PgPool,
}

impl PostgresBotStore {
    /// Create a store over a lazily connected pool, so the service starts while the database is down.
    pub fn connect_lazy(database_url: &str) -> Result<Self> {
        Ok(Self { pool: connect_lazy(database_url, MAX_CONNECTIONS)? })
    }
}

impl FeedStore for PostgresBotStore {
    async fn store_destination_chat_id(&self, chat_id: &str) -> Result<()> {
        settings::store_destination_chat_id(&self.pool, chat_id).await
    }

    async fn delete_destination_chat_id(&self, chat_id: &str) -> Result<bool> {
        settings::delete_destination_chat_id(&self.pool, chat_id).await
    }

    async fn load_poll_interval_seconds(&self) -> Result<Option<u64>> {
        Ok(settings::load(&self.pool).await?.poll_interval_seconds)
    }

    async fn store_poll_interval_seconds(&self, seconds: u64) -> Result<()> {
        settings::store_poll_interval_seconds(&self.pool, seconds).await
    }

    async fn list_active_channels(&self, after: &str, limit: usize) -> Result<Vec<String>> {
        // The (active, username) index serves this filter and order.
        let usernames = sqlx::query_scalar(
            "SELECT username FROM source_channel WHERE active AND username > $1 ORDER BY username LIMIT $2",
        )
        .bind(after)
        .bind(i64::try_from(limit)?)
        .fetch_all(&self.pool)
        .await?;
        Ok(usernames)
    }

    async fn activate_channel(&self, username: &str) -> Result<()> {
        // A returning channel keeps its cursor, so the feed does not resend posts it already delivered.
        sqlx::query(
            "INSERT INTO source_channel (username) VALUES ($1) \
             ON CONFLICT (username) DO UPDATE SET active = true, updated_at = now() WHERE NOT source_channel.active",
        )
        .bind(username)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn deactivate_channel(&self, username: &str) -> Result<bool> {
        let result = sqlx::query("UPDATE source_channel SET active = false, updated_at = now() WHERE username = $1")
            .bind(username)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}
