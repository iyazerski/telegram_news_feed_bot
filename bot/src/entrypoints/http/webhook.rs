use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use common::telegram::bot_api::Update;
use subtle::ConstantTimeEq;
use tracing::error;

use crate::entrypoints::commands::{BotMessenger, CommandHandler};
use crate::use_cases::manage_feed::FeedStore;

const WEBHOOK_SECRET_HEADER: &str = "x-telegram-bot-api-secret-token";

/// Receives updates that Telegram posts to the webhook, which proves itself with the secret token.
#[derive(Debug)]
pub struct Webhook<S, M> {
    path: String,
    secret_token: String,
    commands: CommandHandler<S, M>,
}

impl<S: FeedStore + 'static, M: BotMessenger + 'static> Webhook<S, M> {
    /// Accept updates at `path` that carry `secret_token`, and hand them to `commands`.
    pub fn new(path: String, secret_token: String, commands: CommandHandler<S, M>) -> Self {
        Self { path, secret_token, commands }
    }

    /// Return the route that receives the updates.
    pub fn into_router(self) -> Router {
        let path = self.path.clone();
        Router::new().route(&path, post(receive_update::<S, M>)).with_state(Arc::new(self))
    }
}

/// Handle one webhook update. A failure answers 500, so that Telegram sends the update again later.
async fn receive_update<S: FeedStore, M: BotMessenger>(
    State(webhook): State<Arc<Webhook<S, M>>>,
    headers: HeaderMap,
    update: Result<Json<Update>, JsonRejection>,
) -> Result<&'static str, StatusCode> {
    let secret_token = headers.get(WEBHOOK_SECRET_HEADER).map(|value| value.as_bytes()).unwrap_or_default();
    if !bool::from(secret_token.ct_eq(webhook.secret_token.as_bytes())) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let Json(update) = update.map_err(|rejection| rejection.status())?;
    webhook.commands.handle_update(&update).await.map_err(|update_error| {
        error!("Could not handle Telegram update {}: {update_error:#}", update.update_id);
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok("ok")
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use axum::http::header::CONTENT_TYPE;
    use tower::ServiceExt;

    use super::*;
    use crate::testing::{ADMIN_ID, FakeStore, handler};

    fn webhook_request(secret_token: &str) -> Request<Body> {
        let update = format!(
            r#"{{"update_id": 1, "message": {{"chat": {{"id": 5}}, "from": {{"id": {ADMIN_ID}}}, "text": "/start"}}}}"#
        );
        Request::post("/telegram/webhook")
            .header(WEBHOOK_SECRET_HEADER, secret_token)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(update))
            .unwrap()
    }

    #[tokio::test]
    async fn webhook_updates_need_the_secret_token() {
        let store = FakeStore::default();
        let (commands, _) = handler(&store);
        let router = Webhook::new("/telegram/webhook".to_owned(), "secret".to_owned(), commands).into_router();
        let status = async |request: Request<Body>| router.clone().oneshot(request).await.unwrap().status();

        assert_eq!(status(webhook_request("wrong")).await, StatusCode::UNAUTHORIZED);
        assert_eq!(store.destination(), None);
        assert_eq!(status(webhook_request("secret")).await, StatusCode::OK);
        assert_eq!(store.destination().as_deref(), Some("5"));
    }
}
