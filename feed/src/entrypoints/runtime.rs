use std::time::Duration;

use anyhow::Result;
use common::runtime::run_until_shutdown;
use common::telegram::bot_api::TelegramBotApi;
use tracing::{error, info};

use crate::config::Config;
use crate::infrastructure::database::PostgresFeedStore;
use crate::infrastructure::telegram::media_downloader::TelegramMediaDownloader;
use crate::infrastructure::telegram::web_preview_client::TelegramWebPreviewClient;
use crate::use_cases::forward_posts::PostForwarder;

/// Wire the post forwarder and run its cycles until the process is told to stop.
pub async fn run_forever(config: Config) -> Result<()> {
    let default_interval = Duration::from_secs(config.default_poll_interval_seconds);
    let forwarder = PostForwarder::new(
        PostgresFeedStore::connect_lazy(&config.database_url)?,
        TelegramWebPreviewClient::new(config.preview_http_timeout())?,
        TelegramMediaDownloader::new(config.telegram_http_timeout(), config.post_media_max_bytes)?,
        TelegramBotApi::new(&config.bot_token, config.telegram_http_timeout())?,
        default_interval,
    );

    info!("Feed started");
    // A post in delivery stops with the process; its cursor is not committed, so the next start resends it.
    run_until_shutdown(|| async {
        forwarder.run_cycle().await.unwrap_or_else(|cycle_error| {
            // Keep the service alive through transient database failures.
            error!("Feed cycle failed; retrying after the default interval: {cycle_error:#}");
            default_interval
        })
    })
    .await;
    info!("Feed stopped");
    Ok(())
}
