//! Bot microservice: answers Telegram commands, receives updates by webhook or long polling, and serves the Mini App
//! that manages channel subscriptions, and the poll interval.

mod config;
mod domain;
mod entrypoints;
mod infrastructure;
#[cfg(test)]
mod testing;
mod use_cases;

use anyhow::Result;

use crate::config::Config;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let config = Config::load()?;
    common::runtime::configure_logging(&config.log_level);
    entrypoints::runtime::run_forever(config).await
}
