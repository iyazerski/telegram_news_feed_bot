use std::future::IntoFuture;
use std::time::Duration;

use anyhow::Result;
use common::runtime::shutdown_signal;
use common::telegram::bot_api::TelegramBotApi;
use tokio::net::TcpListener;
use tracing::{info, warn};

use crate::config::{Config, UpdateMode, WebhookTarget};
use crate::entrypoints::commands::CommandHandler;
use crate::entrypoints::http::mini_app::{MiniApp, MiniAppAuth};
use crate::entrypoints::http::site;
use crate::entrypoints::http::webhook::Webhook;
use crate::entrypoints::polling::UpdatePoller;
use crate::infrastructure::database::PostgresBotStore;
use crate::use_cases::manage_feed::Feed;

/// Wire the bot, receive updates the configured way, and serve the Mini App until the process is told to stop.
pub async fn run_forever(config: Config) -> Result<()> {
    // Fail fast on missing webhook settings, before anything starts.
    let webhook_target = match config.bot_update_mode {
        UpdateMode::Webhook => Some(config.webhook_target()?),
        UpdateMode::Polling => None,
    };
    let store = PostgresBotStore::connect_lazy(&config.database_url)?;
    let telegram = TelegramBotApi::new(&config.bot_token, config.telegram_http_timeout())?;
    let feed = Feed::new(store, config.default_poll_interval_seconds);
    let commands = CommandHandler::new(feed.clone(), telegram.clone(), config.admin_user_id);
    let auth = MiniAppAuth::new(&config.bot_token, config.admin_user_id, config.mini_app_auth_max_age_seconds);
    let app = site::router().merge(MiniApp::new(feed, auth).into_router());
    configure_menu_button(&config, &telegram).await;

    let listener = TcpListener::bind((config.bot_webhook_listen_host.as_str(), config.bot_webhook_port)).await?;
    info!("Bot HTTP service started on {}", listener.local_addr()?);
    match webhook_target {
        Some(WebhookTarget { url, secret_token }) => {
            telegram.set_webhook(&url, &secret_token).await?;
            info!("Receiving Telegram updates at {url}");
            let webhook = Webhook::new(config.bot_webhook_path.clone(), secret_token, commands);
            axum::serve(listener, app.merge(webhook.into_router())).with_graceful_shutdown(shutdown_signal()).await?;
        }
        None => {
            if config.bot_delete_webhook_on_polling_start {
                telegram.delete_webhook().await?;
            }
            let poller = UpdatePoller::new(
                commands,
                telegram,
                Duration::from_secs(config.telegram_get_updates_timeout_seconds),
                Duration::from_secs(config.telegram_get_updates_retry_seconds),
            );
            let server = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).into_future();
            // The server stops on the shutdown signal, which also ends polling.
            tokio::select! {
                result = server => result?,
                () = poller.run_forever() => {}
            }
        }
    }
    info!("Bot stopped");
    Ok(())
}

/// Point the bot's menu button at the Mini App when it has a public URL.
async fn configure_menu_button(config: &Config, telegram: &TelegramBotApi) {
    let Some(mini_app_url) = config.mini_app_url().filter(|_| config.bot_configure_menu_button) else {
        return;
    };
    // Telegram keeps the button from earlier starts, so a failure here need not stop the bot.
    match telegram.set_chat_menu_button("Manage Feed", &mini_app_url).await {
        Ok(()) => info!("Configured the Telegram menu button for {mini_app_url}"),
        Err(menu_error) => warn!("Could not configure the Telegram menu button: {menu_error}"),
    }
}
