//! 中心化浏览器内核：每个账号一个真实 Chromium（Chrome / Edge），进程在 S 端。
//!
//! C 端不直连目标站点，只通过 HTTP 拿结构化状态和截图、回传语义化的动作。

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::{Child, Command};
use tokio_tungstenite::tungstenite::Message;
use tracing::info;

use crate::AppState;

type ApiError = (StatusCode, String);
type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub(crate) struct Kernel {
    child: Child,
    ws: Ws,
    next_id: u64,
    port: u16,
}

#[derive(Serialize)]
pub(crate) struct PageState {
    running: bool,
    url: String,
    title: String,
    ready: String,
    width: f64,
    height: f64,
}

#[derive(Deserialize)]
pub(crate) struct NavigateReq {
    url: String,
}

#[derive(Deserialize)]
pub(crate) struct ClickReq {
    x: f64,
    y: f64,
}

#[derive(Deserialize)]
pub(crate) struct TypeReq {
    text: String,
}

#[derive(Deserialize)]
pub(crate) struct KeyReq {
    key: String,
}

#[derive(Deserialize)]
pub(crate) struct EvaluateReq {
    expression: String,
}

#[derive(Serialize)]
pub(crate) struct StartResp {
    running: bool,
    port: u16,
}

fn internal(e: String) -> ApiError {
    (StatusCode::INTERNAL_SERVER_ERROR, e)
}

fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("VSM_DATA_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    if let Some(d) = default_data_dir() {
        return d;
    }
    PathBuf::from("./vsm-data")
}

#[cfg(windows)]
fn default_data_dir() -> Option<PathBuf> {
    std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| PathBuf::from(s).join("vsm").join("data"))
}

#[cfg(not(windows))]
fn default_data_dir() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| PathBuf::from(s).join(".local/share/vsm/data"))
}

fn find_chromium() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("VSM_CHROME") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(pf) = std::env::var("PROGRAMFILES") {
        candidates.push(PathBuf::from(&pf).join("Google/Chrome/Application/chrome.exe"));
        candidates.push(PathBuf::from(&pf).join("Microsoft/Edge/Application/msedge.exe"));
        candidates.push(PathBuf::from(&pf).join("Chromium/Application/chrome.exe"));
    }
    if let Ok(pf) = std::env::var("PROGRAMFILES(X86)") {
        candidates.push(PathBuf::from(&pf).join("Google/Chrome/Application/chrome.exe"));
        candidates.push(PathBuf::from(&pf).join("Microsoft/Edge/Application/msedge.exe"));
    }
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(&la).join("Google/Chrome/Application/chrome.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn free_port() -> Result<u16, String> {
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("local addr: {e}"))?
        .port();
    Ok(port)
}

impl Kernel {
    async fn launch(http: &reqwest::Client, account_id: i64) -> Result<Kernel, String> {
        let exe = find_chromium().ok_or_else(|| {
            "找不到 Chrome / Edge / Chromium，可用 VSM_CHROME 指定可执行文件路径".to_string()
        })?;
        let port = free_port()?;
        let dir = data_dir()
            .join("accounts")
            .join(account_id.to_string())
            .join("profile");
        std::fs::create_dir_all(&dir).map_err(|e| format!("create profile dir: {e}"))?;
        let headed = std::env::var("VSM_BROWSER_HEADED")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let mut args: Vec<String> = vec![
            format!("--remote-debugging-port={port}"),
            "--remote-allow-origins=*".to_string(),
            format!("--user-data-dir={}", dir.display()),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            "--window-size=1280,800".to_string(),
            "--window-position=60,60".to_string(),
        ];
        if !headed {
            args.push("--headless=new".to_string());
        }
        if let Ok(proxy) = std::env::var("VSM_BROWSER_PROXY") {
            let proxy = proxy.trim();
            if !proxy.is_empty() {
                args.push(format!("--proxy-server={proxy}"));
            }
        }
        args.push("about:blank".to_string());

        let mut child = Command::new(&exe)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("启动浏览器失败 {}: {e}", exe.display()))?;

        let base = format!("http://127.0.0.1:{port}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        let mut ws_url: Option<String> = None;
        while tokio::time::Instant::now() < deadline {
            if let Ok(resp) = http.get(format!("{base}/json/list")).send().await {
                if let Ok(text) = resp.text().await {
                    if let Ok(list) = serde_json::from_str::<Vec<Value>>(&text) {
                        ws_url = list
                            .iter()
                            .find(|t| t.get("type").and_then(Value::as_str) == Some("page"))
                            .and_then(|t| t.get("webSocketDebuggerUrl"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        if ws_url.is_some() {
                            break;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let Some(ws_url) = ws_url else {
            let _ = child.kill().await;
            return Err(format!("等待 CDP 端口超时: {base}"));
        };
        let (ws, _) = match tokio_tungstenite::connect_async(&ws_url).await {
            Ok(pair) => pair,
            Err(e) => {
                let _ = child.kill().await;
                return Err(format!("连接 CDP 失败: {e}"));
            }
        };
        let mut kernel = Kernel {
            child,
            ws,
            next_id: 1,
            port,
        };
        kernel.call("Page.enable", json!({})).await?;
        kernel.call("Runtime.enable", json!({})).await?;
        info!(account_id, port, exe = %exe.display(), "browser kernel ready");
        Ok(kernel)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({ "id": id, "method": method, "params": params });
        self.ws
            .send(Message::Text(msg.to_string().into()))
            .await
            .map_err(|e| format!("cdp send: {e}"))?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Err(format!("cdp timeout: {method}"));
            }
            let next = tokio::time::timeout(left, self.ws.next())
                .await
                .map_err(|_| format!("cdp timeout: {method}"))?
                .ok_or_else(|| "cdp websocket closed".to_string())?
                .map_err(|e| format!("cdp recv: {e}"))?;
            if let Message::Text(text) = next {
                let v: Value =
                    serde_json::from_str(text.as_str()).map_err(|e| format!("cdp json: {e}"))?;
                if v.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(err) = v.get("error") {
                        return Err(format!("cdp error: {err}"));
                    }
                    return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                }
            }
        }
    }

    async fn shutdown(&mut self) {
        let _ = self.ws.close(None).await;
        let _ = self.child.kill().await;
    }

    async fn page_state(&mut self) -> Result<PageState, String> {
        let expr = "({url: String(location.href), title: String(document.title), \
                    ready: String(document.readyState), width: Number(innerWidth), \
                    height: Number(innerHeight)})";
        let res = self
            .call(
                "Runtime.evaluate",
                json!({ "expression": expr, "returnByValue": true }),
            )
            .await;
        match res {
            Ok(v) => {
                let val = v
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .cloned()
                    .unwrap_or(Value::Null);
                Ok(PageState {
                    running: true,
                    url: val
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    title: val
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    ready: val
                        .get("ready")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    width: val.get("width").and_then(Value::as_f64).unwrap_or(0.0),
                    height: val.get("height").and_then(Value::as_f64).unwrap_or(0.0),
                })
            }
            Err(_) => Ok(PageState {
                running: true,
                url: String::new(),
                title: String::new(),
                ready: "loading".to_string(),
                width: 0.0,
                height: 0.0,
            }),
        }
    }

    async fn screenshot(&mut self) -> Result<Vec<u8>, String> {
        let v = self
            .call(
                "Page.captureScreenshot",
                json!({ "format": "png", "captureBeyondViewport": false }),
            )
            .await?;
        let data = v
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| "no screenshot data".to_string())?;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| format!("base64: {e}"))
    }

    async fn navigate(&mut self, url: &str) -> Result<(), String> {
        let v = self.call("Page.navigate", json!({ "url": url })).await?;
        if let Some(err) = v.get("errorText").and_then(Value::as_str) {
            if !err.is_empty() {
                return Err(format!("navigate: {err}"));
            }
        }
        Ok(())
    }

    async fn history(&mut self, delta: i64) -> Result<(), String> {
        let v = self.call("Page.getNavigationHistory", json!({})).await?;
        let idx = v.get("currentIndex").and_then(Value::as_i64).unwrap_or(0);
        let target = idx + delta;
        let entries = v
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if target < 0 || target as usize >= entries.len() {
            return Ok(());
        }
        let Some(entry_id) = entries[target as usize].get("id").and_then(Value::as_i64) else {
            return Err("no entry id".to_string());
        };
        self.call(
            "Page.navigateToHistoryEntry",
            json!({ "entryId": entry_id }),
        )
        .await?;
        Ok(())
    }

    async fn reload(&mut self) -> Result<(), String> {
        self.call("Page.reload", json!({})).await?;
        Ok(())
    }

    async fn click(&mut self, x: f64, y: f64) -> Result<(), String> {
        self.call(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none", "buttons": 0 }),
        )
        .await?;
        self.call(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1 }),
        )
        .await?;
        self.call(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": 1 }),
        )
        .await?;
        Ok(())
    }

    async fn insert_text(&mut self, text: &str) -> Result<(), String> {
        self.call("Input.insertText", json!({ "text": text }))
            .await?;
        Ok(())
    }

    async fn press_key(&mut self, key: &str) -> Result<(), String> {
        let (code, vk, text): (&str, i64, Option<&str>) = match key {
            "Enter" => ("Enter", 13, Some("\r")),
            "Tab" => ("Tab", 9, None),
            "Escape" => ("Escape", 27, None),
            "Backspace" => ("Backspace", 8, None),
            "ArrowLeft" => ("ArrowLeft", 37, None),
            "ArrowRight" => ("ArrowRight", 39, None),
            "ArrowUp" => ("ArrowUp", 38, None),
            "ArrowDown" => ("ArrowDown", 40, None),
            _ => return Err(format!("unsupported key: {key}")),
        };
        let down_type = if text.is_some() {
            "keyDown"
        } else {
            "rawKeyDown"
        };
        let mut down = json!({
            "type": down_type,
            "key": key,
            "code": code,
            "windowsVirtualKeyCode": vk,
            "nativeVirtualKeyCode": vk,
        });
        if let Some(t) = text {
            down["text"] = json!(t);
        }
        self.call("Input.dispatchKeyEvent", down).await?;
        self.call(
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp",
                "key": key,
                "code": code,
                "windowsVirtualKeyCode": vk,
                "nativeVirtualKeyCode": vk,
            }),
        )
        .await?;
        Ok(())
    }

    async fn evaluate(&mut self, expression: &str) -> Result<Value, String> {
        let v = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
            )
            .await?;
        if let Some(ex) = v.get("exceptionDetails") {
            return Err(format!("exception: {ex}"));
        }
        Ok(v.get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }
}

async fn ensure_kernel(state: &AppState, account_id: i64) -> Result<u16, ApiError> {
    let mut map = state.browsers.lock().await;
    let mut alive = false;
    let mut port = 0u16;
    if let Some(k) = map.get_mut(&account_id) {
        if let Ok(None) = k.child.try_wait() {
            alive = true;
            port = k.port;
        }
    }
    if alive {
        return Ok(port);
    }
    map.remove(&account_id);
    let kernel = Kernel::launch(&state.http, account_id)
        .await
        .map_err(internal)?;
    let port = kernel.port;
    map.insert(account_id, kernel);
    Ok(port)
}

pub(crate) async fn start(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<StartResp>, ApiError> {
    let port = ensure_kernel(&state, id).await?;
    Ok(Json(StartResp {
        running: true,
        port,
    }))
}

pub(crate) async fn stop(State(state): State<AppState>, Path(id): Path<i64>) -> Json<Value> {
    let mut map = state.browsers.lock().await;
    if let Some(mut k) = map.remove(&id) {
        k.shutdown().await;
    }
    Json(json!({ "running": false }))
}

pub(crate) async fn state(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<PageState>, ApiError> {
    ensure_kernel(&state, id).await?;
    let mut map = state.browsers.lock().await;
    let k = map
        .get_mut(&id)
        .ok_or_else(|| internal("kernel missing".to_string()))?;
    let st = k.page_state().await.map_err(internal)?;
    Ok(Json(st))
}

/// 锁定内核并执行一个操作：先确保内核在跑，再拿可变引用。
macro_rules! with_kernel {
    ($state:expr, $id:expr, $k:ident => $body:expr) => {{
        ensure_kernel(&$state, $id).await?;
        let mut map = $state.browsers.lock().await;
        let $k = map
            .get_mut(&$id)
            .ok_or_else(|| internal("kernel missing".to_string()))?;
        $body
    }};
}

pub(crate) async fn navigate(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<NavigateReq>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        k.navigate(req.url.trim())
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        Ok(Json(json!({ "ok": true })))
    })
}

pub(crate) async fn back(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        k.history(-1).await.map_err(internal)?;
        Ok(Json(json!({ "ok": true })))
    })
}

pub(crate) async fn forward(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        k.history(1).await.map_err(internal)?;
        Ok(Json(json!({ "ok": true })))
    })
}

pub(crate) async fn reload(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        k.reload().await.map_err(internal)?;
        Ok(Json(json!({ "ok": true })))
    })
}

pub(crate) async fn screenshot(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    with_kernel!(state, id, k => {
        let bytes = k.screenshot().await.map_err(internal)?;
        Ok((
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response())
    })
}

pub(crate) async fn click(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<ClickReq>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        k.click(req.x, req.y).await.map_err(internal)?;
        Ok(Json(json!({ "ok": true })))
    })
}

pub(crate) async fn type_text(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<TypeReq>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        k.insert_text(&req.text).await.map_err(internal)?;
        Ok(Json(json!({ "ok": true })))
    })
}

pub(crate) async fn key(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<KeyReq>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        k.press_key(&req.key)
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        Ok(Json(json!({ "ok": true })))
    })
}

pub(crate) async fn evaluate(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<EvaluateReq>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        let value = k.evaluate(&req.expression).await.map_err(internal)?;
        Ok(Json(json!({ "value": value })))
    })
}
