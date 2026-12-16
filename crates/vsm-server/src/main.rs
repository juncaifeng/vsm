//! vsm-server：S 端数据中枢骨架。
//!
//! 现在有健康检查、默认账号、意图接收、媒体代理和中心化浏览器内核。

mod browser;
mod media;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use tokio::sync::Mutex;
use tracing::{info, warn};
use vsm_core::{Account, Intent, TaskAck, PROTOCOL_VERSION};

#[derive(Clone)]
pub(crate) struct AppState {
    next_task_id: Arc<AtomicU64>,
    pub(crate) http: reqwest::Client,
    pub(crate) media_token: Option<String>,
    pub(crate) media_allow: Vec<String>,
    pub(crate) browsers: Arc<Mutex<HashMap<i64, browser::Kernel>>>,
    pub(crate) bookmarks: Arc<std::sync::Mutex<HashMap<i64, Vec<browser::Bookmark>>>>,
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
    protocol: u32,
}

async fn healthz() -> Json<Health> {
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        protocol: PROTOCOL_VERSION,
    })
}

async fn list_accounts() -> Json<Vec<Account>> {
    // 骨架：账号表还没接，先给一个默认账号给浏览器内核用。
    Json(vec![Account {
        id: 1,
        platform: "web".to_string(),
        display_name: "默认账号".to_string(),
    }])
}

async fn submit_intent(State(state): State<AppState>, Json(intent): Json<Intent>) -> Json<TaskAck> {
    // 骨架：真实实现要按 account_id 进队列，由该账号的内核串行执行。
    let task_id = state.next_task_id.fetch_add(1, Ordering::Relaxed) + 1;
    info!(%task_id, ?intent, "intent accepted");
    Json(TaskAck {
        task_id,
        queued: true,
    })
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();

    // 本地测试默认只听回环；Docker 镜像里用 VSM_BIND=0.0.0.0:8080 打开。
    let bind = std::env::var("VSM_BIND").unwrap_or_else(|_| "127.0.0.1:8080".to_string());

    let media_token = std::env::var("VSM_MEDIA_TOKEN")
        .ok()
        .filter(|s| !s.is_empty());
    if media_token.is_none() {
        warn!("VSM_MEDIA_TOKEN 未设置，/api/v1/media 不校验 token，仅限本地验证");
    }
    let media_allow = std::env::var("VSM_MEDIA_ALLOW")
        .unwrap_or_else(|_| "commondatastorage.googleapis.com".to_string())
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();

    let state = AppState {
        next_task_id: Arc::new(AtomicU64::new(0)),
        http: reqwest::Client::new(),
        media_token,
        media_allow,
        browsers: Arc::new(Mutex::new(HashMap::new())),
        bookmarks: Arc::new(std::sync::Mutex::new(browser::load_bookmarks())),
    };

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/accounts", get(list_accounts))
        .route("/api/v1/intents", post(submit_intent))
        .route("/api/v1/media", get(media::handle))
        .route("/api/v1/accounts/{id}/browser/start", post(browser::start))
        .route("/api/v1/accounts/{id}/browser/stop", post(browser::stop))
        .route("/api/v1/accounts/{id}/browser/state", get(browser::state))
        .route(
            "/api/v1/accounts/{id}/browser/screenshot",
            get(browser::screenshot),
        )
        .route(
            "/api/v1/accounts/{id}/browser/navigate",
            post(browser::navigate),
        )
        .route("/api/v1/accounts/{id}/browser/back", post(browser::back))
        .route(
            "/api/v1/accounts/{id}/browser/forward",
            post(browser::forward),
        )
        .route(
            "/api/v1/accounts/{id}/browser/reload",
            post(browser::reload),
        )
        .route("/api/v1/accounts/{id}/browser/click", post(browser::click))
        .route(
            "/api/v1/accounts/{id}/browser/right_click",
            post(browser::right_click),
        )
        .route("/api/v1/accounts/{id}/browser/wheel", post(browser::wheel))
        .route("/api/v1/accounts/{id}/browser/frame", get(browser::frame))
        .route(
            "/api/v1/accounts/{id}/browser/type",
            post(browser::type_text),
        )
        .route("/api/v1/accounts/{id}/browser/key", post(browser::key))
        .route(
            "/api/v1/accounts/{id}/browser/evaluate",
            post(browser::evaluate),
        )
        .route(
            "/api/v1/accounts/{id}/browser/history",
            get(browser::history),
        )
        .route(
            "/api/v1/accounts/{id}/browser/bookmarks",
            get(browser::bookmarks_list).post(browser::bookmark_add),
        )
        .route(
            "/api/v1/accounts/{id}/browser/bookmarks/remove",
            post(browser::bookmark_remove),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .expect("failed to bind VSM_BIND");
    info!(%bind, "vsm-server listening");
    axum::serve(listener, app).await.expect("server error");
}
