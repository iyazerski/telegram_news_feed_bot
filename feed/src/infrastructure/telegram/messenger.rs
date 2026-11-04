use common::telegram::bot_api::{LinkPreview, TelegramBotApi, TelegramError, TelegramUpload};

use crate::use_cases::forward_posts::FeedMessenger;

impl FeedMessenger for TelegramBotApi {
    async fn send_html_message(&self, chat_id: &str, text: &str) -> Result<(), TelegramError> {
        TelegramBotApi::send_html_message(self, chat_id, text, LinkPreview::Show).await
    }

    async fn send_photo(&self, chat_id: &str, photo: TelegramUpload, caption: &str) -> Result<(), TelegramError> {
        TelegramBotApi::send_photo(self, chat_id, photo, caption).await
    }

    async fn send_video(&self, chat_id: &str, video: TelegramUpload, caption: &str) -> Result<(), TelegramError> {
        TelegramBotApi::send_video(self, chat_id, video, caption).await
    }

    async fn send_media_group(
        &self,
        chat_id: &str,
        media: Vec<TelegramUpload>,
        caption: &str,
    ) -> Result<(), TelegramError> {
        TelegramBotApi::send_media_group(self, chat_id, media, caption).await
    }
}
