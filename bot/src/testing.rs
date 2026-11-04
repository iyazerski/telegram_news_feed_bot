//! In-memory fakes and fixtures for tests of the use cases and entrypoints.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use common::telegram::bot_api::{Chat, Message, TelegramError, Update, User};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::entrypoints::commands::{BotMessenger, CommandHandler};
use crate::entrypoints::http::auth::init_data_secret_key;
use crate::use_cases::manage_feed::{Feed, FeedStore};

/// The admin user of the test bot.
pub const ADMIN_ID: i64 = 123;
/// The token of the test bot.
pub const BOT_TOKEN: &str = "123:test-token";

#[derive(Debug, Default)]
struct State {
    destination: Option<String>,
    poll_interval_seconds: Option<u64>,
    /// Whether each channel, by username, is active.
    channels: BTreeMap<String, bool>,
    fail_next_destination_write: bool,
}

/// A store that keeps everything in memory, starting empty. Clones share the same state.
#[derive(Debug, Clone, Default)]
pub struct FakeStore {
    state: Arc<Mutex<State>>,
}

impl FakeStore {
    /// Make the next destination write fail, as during a database outage.
    pub fn fail_next_destination_write(&self) {
        self.state().fail_next_destination_write = true;
    }

    pub fn add_channel(&self, username: &str, active: bool) {
        self.state().channels.insert(username.to_owned(), active);
    }

    pub fn destination(&self) -> Option<String> {
        self.state().destination.clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("fake store lock poisoned")
    }
}

impl FeedStore for FakeStore {
    async fn store_destination_chat_id(&self, chat_id: &str) -> Result<()> {
        let mut state = self.state();
        if std::mem::take(&mut state.fail_next_destination_write) {
            anyhow::bail!("database is unavailable");
        }
        state.destination = Some(chat_id.to_owned());
        Ok(())
    }

    async fn delete_destination_chat_id(&self, chat_id: &str) -> Result<bool> {
        let mut state = self.state();
        let connected = state.destination.as_deref() == Some(chat_id);
        if connected {
            state.destination = None;
        }
        Ok(connected)
    }

    async fn load_poll_interval_seconds(&self) -> Result<Option<u64>> {
        Ok(self.state().poll_interval_seconds)
    }

    async fn store_poll_interval_seconds(&self, seconds: u64) -> Result<()> {
        self.state().poll_interval_seconds = Some(seconds);
        Ok(())
    }

    async fn list_active_channels(&self, after: &str, limit: usize) -> Result<Vec<String>> {
        let state = self.state();
        let active = state.channels.iter().filter(|(username, active)| **active && username.as_str() > after);
        Ok(active.map(|(username, _)| username.clone()).take(limit).collect())
    }

    async fn activate_channel(&self, username: &str) -> Result<()> {
        self.add_channel(username, true);
        Ok(())
    }

    async fn deactivate_channel(&self, username: &str) -> Result<bool> {
        let mut state = self.state();
        let Some(active) = state.channels.get_mut(username) else {
            return Ok(false);
        };
        *active = false;
        Ok(true)
    }
}

/// The (chat, text) replies a [`FakeMessenger`] sent.
pub type SentReplies = Arc<Mutex<Vec<(String, String)>>>;

/// A messenger that records its replies.
#[derive(Debug, Default)]
pub struct FakeMessenger {
    sent: SentReplies,
}

impl BotMessenger for FakeMessenger {
    async fn send_text_message(&self, chat_id: &str, text: &str) -> Result<(), TelegramError> {
        self.sent.lock().expect("sent replies lock poisoned").push((chat_id.to_owned(), text.to_owned()));
        Ok(())
    }
}

/// Return a command handler over `store` for [`ADMIN_ID`], and the replies it sends.
pub fn handler(store: &FakeStore) -> (CommandHandler<FakeStore, FakeMessenger>, SentReplies) {
    let messenger = FakeMessenger::default();
    let sent = Arc::clone(&messenger.sent);
    (CommandHandler::new(Feed::new(store.clone(), 300), messenger, ADMIN_ID), sent)
}

/// Return an update with a text message from `sender_id` in `chat_id`.
pub fn text_update(update_id: i64, sender_id: i64, chat_id: i64, text: &str) -> Update {
    Update {
        update_id,
        message: Some(Message {
            chat: Chat { id: chat_id },
            from: Some(User { id: sender_id }),
            text: Some(text.to_owned()),
        }),
        my_chat_member: None,
    }
}

/// Return init data that Telegram would send for `user_id`, signed at `auth_date` with `bot_token`.
pub fn signed_init_data(bot_token: &str, user_id: i64, auth_date: i64) -> String {
    let user = format!(r#"{{"id": {user_id}, "first_name": "Test"}}"#);
    let fields = [("auth_date", auth_date.to_string()), ("query_id", "AAE".to_owned()), ("user", user)];
    let data_check_string: Vec<String> = fields.iter().map(|(key, value)| format!("{key}={value}")).collect();
    let mut mac = Hmac::<Sha256>::new_from_slice(&init_data_secret_key(bot_token)).expect("HMAC accepts any key");
    mac.update(data_check_string.join("\n").as_bytes());
    let hash = hex::encode(mac.finalize().into_bytes());
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).append_pair("hash", &hash).finish()
}
