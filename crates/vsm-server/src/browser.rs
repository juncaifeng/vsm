//! 中心化浏览器内核：每个账号一个真实 Chromium（Chrome / Edge），进程在 S 端。
//!
//! C 端不直连目标站点，只通过 HTTP 拿结构化状态和画面、回传语义化的动作。
//!
//! 画面有两条路：`frame` 是最新一帧 screencast JPEG（`Page.startScreencast` 由 Chrome 主动推，
//! 用于流畅画面/视频）；`screenshot` 是按需 PNG（`Page.captureScreenshot`）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

use crate::AppState;

type ApiError = (StatusCode, String);
type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type WsSink = SplitSink<Ws, Message>;
type WsReader = SplitStream<Ws>;
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

#[derive(Default)]
struct FrameState {
    seq: u64,
    data: Vec<u8>,
}

pub(crate) struct Kernel {
    child: Child,
    sink: Arc<tokio::sync::Mutex<WsSink>>,
    pending: Pending,
    next_id: u64,
    port: u16,
    frames: Arc<Mutex<FrameState>>,
    _reader: JoinHandle<()>,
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
pub(crate) struct RightClickReq {
    x: f64,
    y: f64,
}

#[derive(Deserialize)]
pub(crate) struct WheelReq {
    x: f64,
    y: f64,
    delta_x: f64,
    delta_y: f64,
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

pub(crate) fn data_dir() -> PathBuf {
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

/// CDP 读协程：把 `id` 响应交给等待的 `call`，把 `Page.screencastFrame` 存成最新帧并回 ack。
fn spawn_cdp_reader(
    mut reader: WsReader,
    sink: Arc<tokio::sync::Mutex<WsSink>>,
    pending: Pending,
    frames: Arc<Mutex<FrameState>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let ack_ids = AtomicU64::new(1_000_000_000);
        while let Some(msg) = reader.next().await {
            let Ok(msg) = msg else { break };
            let Message::Text(text) = msg else { continue };
            let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            if let Some(id) = v.get("id").and_then(Value::as_u64) {
                let Some(tx) = pending.lock().unwrap().remove(&id) else {
                    continue;
                };
                let res = match v.get("error") {
                    Some(err) => Err(format!("cdp error: {err}")),
                    None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = tx.send(res);
                continue;
            }
            if v.get("method").and_then(Value::as_str) == Some("Page.screencastFrame") {
                let params = v.get("params").cloned().unwrap_or(Value::Null);
                if let Some(data) = params.get("data").and_then(Value::as_str) {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) {
                        let mut f = frames.lock().unwrap();
                        f.seq += 1;
                        f.data = bytes;
                    }
                }
                if let Some(session) = params.get("sessionId").and_then(Value::as_i64) {
                    let ack = json!({
                        "id": ack_ids.fetch_add(1, Ordering::Relaxed),
                        "method": "Page.screencastFrameAck",
                        "params": { "sessionId": session },
                    });
                    let mut s = sink.lock().await;
                    let _ = s.send(Message::Text(ack.to_string())).await;
                }
            }
        }
    })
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
        let (sink, reader) = ws.split();
        let sink = Arc::new(tokio::sync::Mutex::new(sink));
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let frames = Arc::new(Mutex::new(FrameState::default()));
        let reader_handle = spawn_cdp_reader(reader, sink.clone(), pending.clone(), frames.clone());
        let mut kernel = Kernel {
            child,
            sink,
            pending,
            next_id: 1,
            port,
            frames,
            _reader: reader_handle,
        };
        kernel.call("Page.enable", json!({})).await?;
        kernel.call("Runtime.enable", json!({})).await?;
        // 固定视口 1240x700，C 端按 1:1 显示不缩放，文字更清晰。
        if let Err(e) = kernel
            .call(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": 1240, "height": 700, "deviceScaleFactor": 1, "mobile": false }),
            )
            .await
        {
            warn!(%e, "setDeviceMetricsOverride 失败");
        }
        let quality: u32 = std::env::var("VSM_SCREENCAST_QUALITY")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|q: &u32| (10..=100).contains(q))
            .unwrap_or(80);
        // 持续推帧（JPEG）；失败不影响按需截图。
        if let Err(e) = kernel
            .call(
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": quality,
                    "maxWidth": 1240,
                    "maxHeight": 700,
                    "everyNthFrame": 1,
                }),
            )
            .await
        {
            warn!(%e, "Page.startScreencast 失败，退回按需截图");
        }
        info!(account_id, port, exe = %exe.display(), "browser kernel ready");
        Ok(kernel)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let msg = json!({ "id": id, "method": method, "params": params });
        let send_res = {
            let mut sink = self.sink.lock().await;
            sink.send(Message::Text(msg.to_string())).await
        };
        if let Err(e) = send_res {
            self.pending.lock().unwrap().remove(&id);
            return Err(format!("cdp send: {e}"));
        }
        match tokio::time::timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("cdp closed: {method}")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("cdp timeout: {method}"))
            }
        }
    }

    async fn shutdown(&mut self) {
        self._reader.abort();
        {
            let mut sink = self.sink.lock().await;
            let _ = sink.close().await;
        }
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

    async fn right_click(&mut self, x: f64, y: f64) -> Result<(), String> {
        self.call(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none", "buttons": 0 }),
        )
        .await?;
        self.call(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": x, "y": y, "button": "right", "buttons": 2, "clickCount": 1 }),
        )
        .await?;
        self.call(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": "right", "buttons": 0, "clickCount": 1 }),
        )
        .await?;
        Ok(())
    }

    async fn wheel(&mut self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<(), String> {
        self.call(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseWheel",
                "x": x,
                "y": y,
                "deltaX": delta_x,
                "deltaY": delta_y,
            }),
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
        let (key_name, code, vk, text): (&str, &str, i64, Option<&str>) = match key {
            "Enter" => ("Enter", "Enter", 13, Some("\r")),
            "Space" | " " => (" ", "Space", 32, Some(" ")),
            "Tab" => ("Tab", "Tab", 9, None),
            "Escape" => ("Escape", "Escape", 27, None),
            "Backspace" => ("Backspace", "Backspace", 8, None),
            "PageUp" => ("PageUp", "PageUp", 33, None),
            "PageDown" => ("PageDown", "PageDown", 34, None),
            "End" => ("End", "End", 35, None),
            "Home" => ("Home", "Home", 36, None),
            "ArrowLeft" => ("ArrowLeft", "ArrowLeft", 37, None),
            "ArrowUp" => ("ArrowUp", "ArrowUp", 38, None),
            "ArrowRight" => ("ArrowRight", "ArrowRight", 39, None),
            "ArrowDown" => ("ArrowDown", "ArrowDown", 40, None),
            _ => return Err(format!("unsupported key: {key}")),
        };
        let down_type = if text.is_some() {
            "keyDown"
        } else {
            "rawKeyDown"
        };
        let mut down = json!({
            "type": down_type,
            "key": key_name,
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
                "key": key_name,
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

pub(crate) async fn frame(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    ensure_kernel(&state, id).await?;
    let map = state.browsers.lock().await;
    let k = map
        .get(&id)
        .ok_or_else(|| internal("kernel missing".to_string()))?;
    let (seq, data) = {
        let f = k.frames.lock().unwrap();
        (f.seq, f.data.clone())
    };
    if data.is_empty() {
        return Err((StatusCode::NOT_FOUND, "no frame yet".to_string()));
    }
    let mut resp = (
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        data,
    )
        .into_response();
    if let Ok(v) = header::HeaderValue::from_str(&seq.to_string()) {
        resp.headers_mut()
            .insert(header::HeaderName::from_static("x-frame-seq"), v);
    }
    Ok(resp)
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

pub(crate) async fn right_click(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<RightClickReq>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        k.right_click(req.x, req.y).await.map_err(internal)?;
        Ok(Json(json!({ "ok": true })))
    })
}

pub(crate) async fn wheel(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<WheelReq>,
) -> Result<Json<Value>, ApiError> {
    with_kernel!(state, id, k => {
        k.wheel(req.x, req.y, req.delta_x, req.delta_y)
            .await
            .map_err(internal)?;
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Bookmark {
    url: String,
    title: String,
}

#[derive(Deserialize)]
pub(crate) struct BookmarkReq {
    url: String,
    #[serde(default)]
    title: String,
}

#[derive(Serialize)]
pub(crate) struct HistoryEntry {
    url: String,
    title: String,
    current: bool,
}

pub(crate) fn load_bookmarks() -> HashMap<i64, Vec<Bookmark>> {
    match std::fs::read_to_string(data_dir().join("bookmarks.json")) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => HashMap::new(),
    }
}

pub(crate) fn save_bookmarks(state: &AppState) {
    let data = match state.bookmarks.lock() {
        Ok(m) => serde_json::to_string(&*m).unwrap_or_default(),
        Err(_) => return,
    };
    if data.is_empty() {
        return;
    }
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("bookmarks.json"), data);
}

pub(crate) async fn history(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<HistoryEntry>>, ApiError> {
    with_kernel!(state, id, k => {
        let v = k
            .call("Page.getNavigationHistory", json!({}))
            .await
            .map_err(internal)?;
        let idx = v.get("currentIndex").and_then(Value::as_i64).unwrap_or(-1);
        let entries = v
            .get("entries")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .map(|(i, e)| HistoryEntry {
                        url: e.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
                        title: e.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                        current: i as i64 == idx,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(Json(entries))
    })
}

pub(crate) async fn bookmarks_list(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Json<Vec<Bookmark>> {
    let list = state
        .bookmarks
        .lock()
        .map(|m| m.get(&id).cloned().unwrap_or_default())
        .unwrap_or_default();
    Json(list)
}

pub(crate) async fn bookmark_add(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<BookmarkReq>,
) -> Json<Vec<Bookmark>> {
    let url = req.url.trim().to_string();
    let mut list = Vec::new();
    if !url.is_empty() {
        {
            if let Ok(mut m) = state.bookmarks.lock() {
                let v = m.entry(id).or_default();
                if let Some(b) = v.iter_mut().find(|b| b.url == url) {
                    b.title = req.title.clone();
                } else {
                    v.push(Bookmark {
                        url: url.clone(),
                        title: req.title.clone(),
                    });
                }
                list = v.clone();
            }
        }
        save_bookmarks(&state);
    }
    Json(list)
}

pub(crate) async fn bookmark_remove(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<BookmarkReq>,
) -> Json<Vec<Bookmark>> {
    let url = req.url.trim().to_string();
    let mut list = Vec::new();
    {
        if let Ok(mut m) = state.bookmarks.lock() {
            if let Some(v) = m.get_mut(&id) {
                v.retain(|b| b.url != url);
                list = v.clone();
            }
        }
    }
    save_bookmarks(&state);
    Json(list)
}
