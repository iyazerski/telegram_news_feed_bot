use std::time::Duration;

use anyhow::Result;
use common::settings::AppSettings;
use common::telegram::bot_api::{TelegramError, TelegramUpload};
use futures::future::join_all;
use tracing::{error, info, warn};

use crate::domain::messages::{MediaMessages, build_media_messages, build_text_messages};
use crate::domain::posts::{DiscoveredPost, SourceChannel};

// Channels per database page. Each page's previews are fetched together, which also caps concurrent requests.
const CHANNEL_PAGE_SIZE: usize = 10;

/// Where subscriptions, cursors, and feed settings are kept.
pub trait FeedStore {
    async fn load_settings(&self) -> Result<AppSettings>;
    /// Return up to `limit` active channels after the `after` username, in username order.
    async fn list_active_channels(&self, after: &str, limit: usize) -> Result<Vec<SourceChannel>>;
    /// Move an active channel's cursor forward to `message_id`, and return false when the channel is not active.
    async fn commit_post(&self, source_channel: &str, message_id: i32) -> Result<bool>;
}

/// Why a channel's new posts could not be read this cycle.
#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    /// Neither Telegram host answered with the page, which is usually transient.
    #[error("Telegram web preview is unavailable: {0}")]
    Unavailable(String),
    /// The page is not in the shape the parser expects, as after a Telegram markup change.
    #[error("Telegram web preview is unreadable: {0:#}")]
    Unreadable(anyhow::Error),
}

/// Where new channel posts come from.
pub trait PreviewSource {
    /// Return the posts of `channel` newer than its cursor, oldest first.
    async fn fetch_new_posts(&self, channel: &SourceChannel) -> Result<Vec<DiscoveredPost>, PreviewError>;
}

/// Where post media comes from.
pub trait MediaSource {
    /// Download up to an album's worth of media and prepare it as Bot API uploads.
    async fn download_media(&self, media_urls: &[String]) -> Result<Vec<TelegramUpload>>;
}

/// Where reposts go.
pub trait FeedMessenger {
    async fn send_html_message(&self, chat_id: &str, text: &str) -> Result<(), TelegramError>;
    async fn send_photo(&self, chat_id: &str, photo: TelegramUpload, caption: &str) -> Result<(), TelegramError>;
    async fn send_video(&self, chat_id: &str, video: TelegramUpload, caption: &str) -> Result<(), TelegramError>;
    async fn send_media_group(
        &self,
        chat_id: &str,
        media: Vec<TelegramUpload>,
        caption: &str,
    ) -> Result<(), TelegramError>;
}

/// Finds new posts on subscribed channels' web previews and reposts them to the bot chat in order.
#[derive(Debug)]
pub struct PostForwarder<S, P, D, M> {
    store: S,
    previews: P,
    media: D,
    messenger: M,
    default_poll_interval: Duration,
}

impl<S: FeedStore, P: PreviewSource, D: MediaSource, M: FeedMessenger> PostForwarder<S, P, D, M> {
    /// Create the forwarding use case over its storage, preview, media, and messaging boundaries.
    pub fn new(store: S, previews: P, media: D, messenger: M, default_poll_interval: Duration) -> Self {
        Self { store, previews, media, messenger, default_poll_interval }
    }

    /// Forward the new posts of every active channel once, and return how long to wait before the next cycle.
    pub async fn run_cycle(&self) -> Result<Duration> {
        let settings = self.store.load_settings().await?;
        match &settings.destination_chat_id {
            Some(destination) => self.forward_new_posts(destination).await?,
            // Posts stay undelivered on their channels' pages until there is a chat to send them to: before the first
            // /start, and while the chat has blocked the bot.
            None => info!("No bot chat to forward posts to; waiting for /start"),
        }
        Ok(settings.poll_interval_seconds.map_or(self.default_poll_interval, Duration::from_secs))
    }

    async fn forward_new_posts(&self, destination: &str) -> Result<()> {
        let mut after = String::new();
        loop {
            let channels = self.store.list_active_channels(&after, CHANNEL_PAGE_SIZE).await?;
            // Fetch the whole page before delivering, so slow uploads cannot hold pending preview requests into timeouts.
            let discovered = join_all(channels.iter().map(|channel| self.discover_posts(channel))).await;
            for (channel, posts) in channels.iter().zip(discovered) {
                self.forward_channel_posts(destination, &channel.username, posts).await?;
            }
            match channels.last() {
                Some(last) if channels.len() == CHANNEL_PAGE_SIZE => after.clone_from(&last.username),
                _ => return Ok(()),
            }
        }
    }

    /// Return a channel's new posts, or none when its preview cannot be read this cycle.
    async fn discover_posts(&self, channel: &SourceChannel) -> Vec<DiscoveredPost> {
        let username = &channel.username;
        match self.previews.fetch_new_posts(channel).await {
            Ok(posts) => posts,
            Err(preview_error @ PreviewError::Unavailable(_)) => {
                warn!("Skipping @{username} until the next cycle: {preview_error}");
                Vec::new()
            }
            Err(preview_error @ PreviewError::Unreadable(_)) => {
                error!("Skipping @{username} until the next cycle: {preview_error}");
                Vec::new()
            }
        }
    }

    /// Deliver a channel's posts oldest first, committing each, until one has to wait for the next cycle.
    async fn forward_channel_posts(
        &self,
        destination: &str,
        source_channel: &str,
        posts: Vec<DiscoveredPost>,
    ) -> Result<()> {
        for post in posts {
            let post_ref = format!("@{source_channel}/{}", post.message_id);
            match self.deliver_post(destination, &post).await {
                Ok(()) => info!("Forwarded {post_ref}"),
                // Later posts wait too, so that the channel's posts arrive in order.
                Err(delivery_error) if delivery_error.is_retryable() => {
                    warn!("Could not forward {post_ref}; retrying next cycle: {delivery_error}");
                    return Ok(());
                }
                // Telegram would reject the post again, so it is committed and skipped.
                Err(delivery_error) => error!("Telegram rejected {post_ref}: {delivery_error}"),
            }
            if !self.store.commit_post(source_channel, post.message_id).await? {
                info!("Stopped after {post_ref}: the channel is no longer active");
                return Ok(());
            }
        }
        Ok(())
    }

    /// Deliver one post as text messages, or as a photo, video, or album followed by any text the caption lacks.
    async fn deliver_post(&self, destination: &str, post: &DiscoveredPost) -> Result<(), TelegramError> {
        let media = match self.media.download_media(&post.media_urls).await {
            Ok(media) => media,
            Err(media_error) => {
                warn!(
                    "Forwarding @{}/{} with its source link instead of media: {media_error:#}",
                    post.source_channel, post.message_id
                );
                let post = DiscoveredPost { media_unavailable: true, ..post.clone() };
                return self.send_text_messages(destination, &post).await;
            }
        };
        if media.is_empty() {
            return self.send_text_messages(destination, post).await;
        }

        let MediaMessages { caption, follow_ups } = build_media_messages(post);
        match <[TelegramUpload; 1]>::try_from(media) {
            Ok([upload]) if upload.is_video() => self.messenger.send_video(destination, upload, &caption).await?,
            Ok([upload]) => self.messenger.send_photo(destination, upload, &caption).await?,
            Err(media) => self.messenger.send_media_group(destination, media, &caption).await?,
        }
        self.send_html_messages(destination, follow_ups).await
    }

    async fn send_text_messages(&self, destination: &str, post: &DiscoveredPost) -> Result<(), TelegramError> {
        self.send_html_messages(destination, build_text_messages(post)).await
    }

    async fn send_html_messages(&self, destination: &str, messages: Vec<String>) -> Result<(), TelegramError> {
        for message in messages {
            self.messenger.send_html_message(destination, &message).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    const INTERVAL: Duration = Duration::from_secs(600);
    const DEFAULT_INTERVAL: Duration = Duration::from_secs(300);

    /// An in-memory store of (username, cursor) channels that records the size of each page it returns.
    struct FakeStore {
        settings: AppSettings,
        channels: Mutex<Vec<(String, i32)>>,
        page_sizes: Mutex<Vec<usize>>,
    }

    impl FakeStore {
        fn with_channels(usernames: &[&str]) -> Self {
            Self {
                settings: AppSettings {
                    destination_chat_id: Some("@dest".to_owned()),
                    poll_interval_seconds: Some(INTERVAL.as_secs()),
                },
                channels: Mutex::new(usernames.iter().map(|username| ((*username).to_owned(), 0)).collect()),
                page_sizes: Mutex::default(),
            }
        }

        fn cursor(&self, username: &str) -> i32 {
            self.channels.lock().unwrap().iter().find(|(name, _)| name == username).unwrap().1
        }
    }

    impl FeedStore for FakeStore {
        async fn load_settings(&self) -> Result<AppSettings> {
            Ok(self.settings.clone())
        }

        async fn list_active_channels(&self, after: &str, limit: usize) -> Result<Vec<SourceChannel>> {
            let mut channels: Vec<SourceChannel> = self
                .channels
                .lock()
                .unwrap()
                .iter()
                .filter(|(username, _)| username.as_str() > after)
                .map(|(username, cursor)| SourceChannel {
                    username: username.clone(),
                    last_committed_message_id: *cursor,
                })
                .collect();
            channels.sort_by(|left, right| left.username.cmp(&right.username));
            channels.truncate(limit);
            self.page_sizes.lock().unwrap().push(channels.len());
            Ok(channels)
        }

        async fn commit_post(&self, source_channel: &str, message_id: i32) -> Result<bool> {
            let mut channels = self.channels.lock().unwrap();
            let Some((_, cursor)) = channels.iter_mut().find(|(username, _)| username == source_channel) else {
                return Ok(false);
            };
            *cursor = (*cursor).max(message_id);
            Ok(true)
        }
    }

    /// A channel's preview: its posts, or a page that cannot be read.
    enum FakePreview {
        Posts(Vec<DiscoveredPost>),
        Unreadable,
    }

    /// Previews by username; a missing one is unavailable. Records requested usernames.
    #[derive(Default)]
    struct FakePreviews {
        previews: HashMap<String, FakePreview>,
        requested: Mutex<Vec<String>>,
    }

    impl PreviewSource for FakePreviews {
        async fn fetch_new_posts(&self, channel: &SourceChannel) -> Result<Vec<DiscoveredPost>, PreviewError> {
            self.requested.lock().unwrap().push(channel.username.clone());
            match self.previews.get(&channel.username) {
                Some(FakePreview::Posts(posts)) => Ok(posts
                    .iter()
                    .filter(|post| post.message_id > channel.last_committed_message_id)
                    .cloned()
                    .collect()),
                Some(FakePreview::Unreadable) => Err(PreviewError::Unreadable(anyhow::anyhow!("no owner name"))),
                None => Err(PreviewError::Unavailable("offline".to_owned())),
            }
        }
    }

    /// Media that downloads as one upload per URL, a video for `.mp4`, or fails when `fail` is set.
    #[derive(Default)]
    struct FakeMedia {
        fail: bool,
    }

    impl MediaSource for FakeMedia {
        async fn download_media(&self, media_urls: &[String]) -> Result<Vec<TelegramUpload>> {
            if self.fail {
                anyhow::bail!("media unavailable");
            }
            Ok(media_urls.iter().enumerate().map(|(index, url)| upload(index, url.ends_with(".mp4"))).collect())
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Sent {
        Html(String),
        Photo(TelegramUpload, String),
        Video(TelegramUpload, String),
        Album(Vec<TelegramUpload>, String),
    }

    /// A messenger that records what it sends to @dest, or fails every send with `error`.
    #[derive(Default)]
    struct FakeMessenger {
        error: Option<fn() -> TelegramError>,
        sent: Mutex<Vec<Sent>>,
    }

    impl FakeMessenger {
        fn record(&self, chat_id: &str, sent: Sent) -> Result<(), TelegramError> {
            if let Some(error) = self.error {
                return Err(error());
            }
            assert_eq!(chat_id, "@dest");
            self.sent.lock().unwrap().push(sent);
            Ok(())
        }
    }

    impl FeedMessenger for FakeMessenger {
        async fn send_html_message(&self, chat_id: &str, text: &str) -> Result<(), TelegramError> {
            self.record(chat_id, Sent::Html(text.to_owned()))
        }

        async fn send_photo(&self, chat_id: &str, photo: TelegramUpload, caption: &str) -> Result<(), TelegramError> {
            self.record(chat_id, Sent::Photo(photo, caption.to_owned()))
        }

        async fn send_video(&self, chat_id: &str, video: TelegramUpload, caption: &str) -> Result<(), TelegramError> {
            self.record(chat_id, Sent::Video(video, caption.to_owned()))
        }

        async fn send_media_group(
            &self,
            chat_id: &str,
            media: Vec<TelegramUpload>,
            caption: &str,
        ) -> Result<(), TelegramError> {
            self.record(chat_id, Sent::Album(media, caption.to_owned()))
        }
    }

    type Service = PostForwarder<FakeStore, FakePreviews, FakeMedia, FakeMessenger>;

    fn service(store: FakeStore, previews: FakePreviews, media: FakeMedia, messenger: FakeMessenger) -> Service {
        PostForwarder::new(store, previews, media, messenger, DEFAULT_INTERVAL)
    }

    fn upload(index: usize, is_video: bool) -> TelegramUpload {
        let (kind, extension, content_type) =
            if is_video { ("video", "mp4", "video/mp4") } else { ("photo", "jpg", "image/jpeg") };
        TelegramUpload {
            field_name: format!("media{index}"),
            filename: format!("telegram-media-{index}.{extension}"),
            content: format!("{kind}-{index}").into_bytes(),
            content_type: content_type.to_owned(),
        }
    }

    fn post(message_id: i32, text_html: &str, media_urls: &[&str]) -> DiscoveredPost {
        DiscoveredPost {
            text_html: text_html.to_owned(),
            media_urls: media_urls.iter().map(|url| (*url).to_owned()).collect(),
            ..channel_post("example", message_id)
        }
    }

    fn channel_post(username: &str, message_id: i32) -> DiscoveredPost {
        DiscoveredPost {
            source_channel: username.to_owned(),
            channel_display_name: "Example News".to_owned(),
            message_id,
            text_html: format!("Post {message_id}"),
            media_urls: Vec::new(),
            post_url: format!("https://t.me/{username}/{message_id}"),
            media_unavailable: false,
        }
    }

    fn rejection() -> TelegramError {
        TelegramError::Api { method: "sendMessage", description: "Bad Request".to_owned(), error_code: 400 }
    }

    fn rate_limit() -> TelegramError {
        TelegramError::Api { method: "sendMessage", description: "Too Many".to_owned(), error_code: 429 }
    }

    async fn forward(service: &Service, posts: Vec<DiscoveredPost>) -> Vec<Sent> {
        service.forward_channel_posts("@dest", "example", posts).await.unwrap();
        std::mem::take(&mut *service.messenger.sent.lock().unwrap())
    }

    fn delivery_service(media: FakeMedia, messenger: FakeMessenger) -> Service {
        service(FakeStore::with_channels(&["example"]), FakePreviews::default(), media, messenger)
    }

    #[tokio::test]
    async fn posts_are_sent_with_the_matching_telegram_method_and_committed() {
        let forwarding = delivery_service(FakeMedia::default(), FakeMessenger::default());
        let caption = |text: &str| format!("<b><u>Example News</u></b>\n\n{text}");

        let text = forward(&forwarding, vec![post(1, r#"Hi <a href="https://example.com">x</a>"#, &[])]).await;
        let photo = forward(&forwarding, vec![post(2, "<b>Photo</b>", &["https://cdn.example/a.jpg"])]).await;
        let video = forward(&forwarding, vec![post(3, "Video", &["https://cdn.example/a.mp4"])]).await;
        let album =
            forward(&forwarding, vec![post(4, "Album", &["https://cdn.example/a.jpg", "https://cdn.example/b.mp4"])])
                .await;

        assert_eq!(text, [Sent::Html(caption(r#"Hi <a href="https://example.com">x</a>"#))]);
        assert_eq!(photo, [Sent::Photo(upload(0, false), caption("<b>Photo</b>"))]);
        assert_eq!(video, [Sent::Video(upload(0, true), caption("Video"))]);
        assert_eq!(album, [Sent::Album(vec![upload(0, false), upload(1, true)], caption("Album"))]);
        assert_eq!(forwarding.store.cursor("example"), 4);
    }

    #[tokio::test]
    async fn unavailable_media_is_replaced_by_the_source_link() {
        // Media the preview does not expose, and media that fails to download, both link to the source post.
        let exposed_none = DiscoveredPost { media_unavailable: true, ..post(1, "Post text", &[]) };
        let failing = delivery_service(FakeMedia { fail: true }, FakeMessenger::default());
        let unexposed = delivery_service(FakeMedia::default(), FakeMessenger::default());

        let failed_download = forward(&failing, vec![post(1, "Post text", &["https://cdn.example/a.jpg"])]).await;
        let unexposed_media = forward(&unexposed, vec![exposed_none]).await;

        let expected = [Sent::Html("<b><u>Example News</u></b>\n\nPost text\n\nhttps://t.me/example/1".to_owned())];
        assert_eq!(failed_download, expected);
        assert_eq!(unexposed_media, expected);
        assert_eq!(failing.store.cursor("example"), 1);
    }

    #[tokio::test]
    async fn a_body_too_long_for_the_caption_follows_the_media() {
        let body = "a".repeat(1020);
        let forwarding = delivery_service(FakeMedia::default(), FakeMessenger::default());

        let sent = forward(&forwarding, vec![post(1, &body, &["https://cdn.example/a.jpg"])]).await;

        assert_eq!(sent, [Sent::Photo(upload(0, false), "<b><u>Example News</u></b>".to_owned()), Sent::Html(body)]);
    }

    #[tokio::test]
    async fn transient_failures_hold_the_channel_and_rejections_skip_the_post() {
        let held = delivery_service(
            FakeMedia::default(),
            FakeMessenger { error: Some(rate_limit), ..FakeMessenger::default() },
        );
        let rejected = delivery_service(
            FakeMedia::default(),
            FakeMessenger { error: Some(rejection), ..FakeMessenger::default() },
        );

        forward(&held, vec![post(1, "One", &[]), post(2, "Two", &[])]).await;
        forward(&rejected, vec![post(1, "One", &[]), post(2, "Two", &[])]).await;

        assert_eq!(held.store.cursor("example"), 0);
        assert_eq!(rejected.store.cursor("example"), 2);
    }

    #[tokio::test]
    async fn a_cycle_pages_through_channels_and_isolates_unreadable_previews() {
        // 23 channels take three pages. One preview is offline and one cannot be parsed; the others still forward.
        let usernames: Vec<String> = (0..23).map(|index| format!("channel{index:02}")).collect();
        let mut previews: HashMap<String, FakePreview> = usernames
            .iter()
            .map(|username| (username.clone(), FakePreview::Posts(vec![channel_post(username, 5)])))
            .collect();
        previews.remove("channel03");
        previews.insert("channel04".to_owned(), FakePreview::Unreadable);
        let names: Vec<&str> = usernames.iter().map(String::as_str).collect();
        let forwarding = service(
            FakeStore::with_channels(&names),
            FakePreviews { previews, ..FakePreviews::default() },
            FakeMedia::default(),
            FakeMessenger::default(),
        );

        let interval = forwarding.run_cycle().await.unwrap();

        assert_eq!(interval, INTERVAL);
        assert_eq!(*forwarding.store.page_sizes.lock().unwrap(), [10, 10, 3]);
        assert_eq!(*forwarding.previews.requested.lock().unwrap(), usernames);
        assert_eq!(forwarding.messenger.sent.lock().unwrap().len(), 21);
        assert_eq!(forwarding.store.cursor("channel03"), 0);
        assert_eq!(forwarding.store.cursor("channel04"), 0);
        assert_eq!(forwarding.store.cursor("channel22"), 5);
    }

    #[tokio::test]
    async fn a_cycle_without_settings_fetches_nothing_and_waits_the_default_interval() {
        let store = FakeStore { settings: AppSettings::default(), ..FakeStore::with_channels(&["example"]) };
        let forwarding = service(store, FakePreviews::default(), FakeMedia::default(), FakeMessenger::default());

        assert_eq!(forwarding.run_cycle().await.unwrap(), DEFAULT_INTERVAL);
        assert!(forwarding.previews.requested.lock().unwrap().is_empty());
    }
}
