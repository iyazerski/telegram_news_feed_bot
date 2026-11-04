//! Feed microservice: polls the public web previews of subscribed Telegram channels and reposts their new posts to
//! the bot chat, one channel cursor at a time.

mod config;
mod domain;
mod entrypoints;
mod infrastructure;
mod use_cases;

use anyhow::Result;

use crate::config::Config;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let config = Config::load()?;
    common::runtime::configure_logging(&config.log_level);
    entrypoints::runtime::run_forever(config).await
}
