//! vsm-client：C 端工作台。
//!
//! 中心化浏览器：S 端跑真实浏览器内核，这里只显示它给的状态和帧，
//! 把点击、滚轮、右键、输入这类动作发回去。
//! 会话用 VSM_ACCOUNT_ID 区分：同一个 id 的多个 C 端共享同一份 S 端会话，不同 id 各看各。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rune::{
    App, AppSpec, Cx, El, Pixels, PointerButton, PointerEvent, SurfaceFit, TextEdit, Tx, Waker,
    WheelEvent, WheelHandler, col, el, row, text,
};
use rune_kit::{Button, ButtonVariant, Kit, TextInput};
use vsm_core::PROTOCOL_VERSION;

#[derive(Default)]
struct Shared {
    seq: u64,
    shot_seq: u64,
    lists_seq: u64,
    connected: bool,
    error: String,
    url: String,
    title: String,
    ready: String,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    fps: f64,
    history: Vec<(String, String)>,
    bookmarks: Vec<(String, String)>,
}

struct State {
    base: String,
    account: String,
    url_input: TextEdit,
    pixels: Pixels,
    shared: Arc<Mutex<Shared>>,
    applied_seq: u64,
    applied_shot: u64,
    applied_lists: u64,
    connected: bool,
    error: String,
    page_url: String,
    page_title: String,
    ready: String,
    shot_w: u32,
    shot_h: u32,
    has_shot: bool,
    fps: f64,
    history: Vec<(String, String)>,
    bookmarks: Vec<(String, String)>,
    panel: u8,
}

fn initial() -> State {
    let base =
        std::env::var("VSM_SERVER_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
    let account = std::env::var("VSM_ACCOUNT_ID").unwrap_or_else(|_| "1".to_string());
    State {
        base,
        account,
        url_input: TextEdit::default(),
        pixels: Pixels::new(),
        shared: Arc::new(Mutex::new(Shared::default())),
        applied_seq: 0,
        applied_shot: 0,
        applied_lists: 0,
        connected: false,
        error: String::new(),
        page_url: String::new(),
        page_title: String::new(),
        ready: String::new(),
        shot_w: 0,
        shot_h: 0,
        has_shot: false,
        fps: 0.0,
        history: Vec::new(),
        bookmarks: Vec::new(),
        panel: 0,
    }
}

fn setup(s: &mut State, waker: Waker) {
    let shared = s.shared.clone();
    let base = s.base.clone();
    let account = s.account.clone();
    std::thread::spawn(move || worker(base, account, shared, waker));
}

fn get_items(client: &reqwest::blocking::Client, url: &str) -> Vec<(String, String)> {
    let Ok(resp) = client.get(url).send() else {
        return Vec::new();
    };
    let Ok(resp) = resp.error_for_status() else {
        return Vec::new();
    };
    let Ok(v) = resp.json::<serde_json::Value>() else {
        return Vec::new();
    };
    v.as_array()
        .map(|arr| {
            arr.iter()
                .map(|e| {
                    (
                        e.get("title")
                            .and_then(|t| t.as_str())
                            .unwrap_or("")
                            .to_string(),
                        e.get("url")
                            .and_then(|t| t.as_str())
                            .unwrap_or("")
                            .to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn worker(base: String, account: String, shared: Arc<Mutex<Shared>>, waker: Waker) {
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(2000))
        .build()
    {
        Ok(c) => c,
        Err(_) => reqwest::blocking::Client::new(),
    };
    let prefix = format!("{base}/api/v1/accounts/{account}");
    let state_url = format!("{prefix}/browser/state");
    let frame_url = format!("{prefix}/browser/frame");
    let shot_url = format!("{prefix}/browser/screenshot");
    let history_url = format!("{prefix}/browser/history");
    let bookmarks_url = format!("{prefix}/browser/bookmarks");
    let mut last_frame_seq: u64 = 0;
    let mut last_frame_at: Option<Instant> = None;
    let mut next_state = Instant::now();
    let mut next_shot = Instant::now();
    let mut fps_since = Instant::now();
    let mut fps_count: u32 = 0;

    loop {
        let now = Instant::now();
        let mut dirty = false;

        if now >= next_state {
            next_state = now + Duration::from_millis(420);
            let mut connected = false;
            let mut error = String::new();
            let mut url = String::new();
            let mut title = String::new();
            let mut ready = String::new();
            match client
                .get(&state_url)
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json::<serde_json::Value>())
            {
                Ok(v) => {
                    connected = true;
                    url = v["url"].as_str().unwrap_or("").to_string();
                    title = v["title"].as_str().unwrap_or("").to_string();
                    ready = v["ready"].as_str().unwrap_or("").to_string();
                }
                Err(e) => error = format!("S 端未连接：{e}"),
            }
            let hist = get_items(&client, &history_url);
            let bms = get_items(&client, &bookmarks_url);
            let mut g = shared.lock().unwrap();
            g.connected = connected;
            g.error = error;
            g.url = url;
            g.title = title;
            g.ready = ready;
            if g.history != hist || g.bookmarks != bms {
                g.history = hist;
                g.bookmarks = bms;
                g.lists_seq += 1;
            }
            g.seq += 1;
            dirty = true;
        }

        let mut got_frame = false;
        if let Ok(resp) = client.get(&frame_url).send()
            && resp.status().is_success()
        {
            let seq = resp
                .headers()
                .get("x-frame-seq")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            if seq != 0 && seq != last_frame_seq {
                last_frame_seq = seq;
                got_frame = true;
                if let Ok(bytes) = resp.bytes()
                    && let Ok(img) = image::load_from_memory(&bytes)
                {
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    let raw = rgba.into_raw();
                    let mut g = shared.lock().unwrap();
                    g.width = w;
                    g.height = h;
                    g.rgba = raw;
                    g.shot_seq += 1;
                    g.seq += 1;
                    fps_count += 1;
                    dirty = true;
                }
            }
        }
        if got_frame {
            last_frame_at = Some(now);
        }

        let no_frames =
            last_frame_at.is_none_or(|t| now.duration_since(t) > Duration::from_secs(2));
        if no_frames
            && now >= next_shot
            && let Ok(resp) = client.get(&shot_url).send()
            && resp.status().is_success()
            && let Ok(bytes) = resp.bytes()
            && let Ok(img) = image::load_from_memory(&bytes)
        {
            next_shot = now + Duration::from_millis(450);
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let raw = rgba.into_raw();
            let mut g = shared.lock().unwrap();
            g.width = w;
            g.height = h;
            g.rgba = raw;
            g.shot_seq += 1;
            g.seq += 1;
            dirty = true;
        }

        let elapsed = fps_since.elapsed().as_secs_f64();
        if elapsed >= 1.0 {
            let mut g = shared.lock().unwrap();
            g.fps = fps_count as f64 / elapsed;
            fps_count = 0;
            fps_since = Instant::now();
            g.seq += 1;
            dirty = true;
        }

        if dirty {
            waker.as_ref()();
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn poll(s: &mut State, _dt: f64, _tx: &mut Tx) -> bool {
    let Ok(mut g) = s.shared.lock() else {
        return false;
    };
    if g.seq == s.applied_seq {
        return false;
    }
    s.applied_seq = g.seq;
    s.connected = g.connected;
    s.error = g.error.clone();
    s.page_url = g.url.clone();
    s.page_title = g.title.clone();
    s.ready = g.ready.clone();
    s.fps = g.fps;
    if g.lists_seq != s.applied_lists {
        s.applied_lists = g.lists_seq;
        s.history = g.history.clone();
        s.bookmarks = g.bookmarks.clone();
    }
    if g.shot_seq != s.applied_shot {
        s.applied_shot = g.shot_seq;
        s.shot_w = g.width;
        s.shot_h = g.height;
        let raw = std::mem::take(&mut g.rgba);
        s.pixels.set(g.width, g.height, raw);
        s.has_shot = g.width > 0 && g.height > 0;
    }
    true
}

fn post(base: &str, account: &str, path: &str, body: serde_json::Value) {
    let client = reqwest::blocking::Client::new();
    let url = format!("{base}/api/v1/accounts/{account}{path}");
    let _ = client.post(url).json(&body).send();
}

fn fire(s: &State, path: &'static str, body: serde_json::Value) {
    let base = s.base.clone();
    let account = s.account.clone();
    std::thread::spawn(move || post(&base, &account, path, body));
}

fn normalize_url(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        String::new()
    } else if t.contains("://") {
        t.to_string()
    } else {
        format!("https://{t}")
    }
}

fn open_url(s: &mut State) {
    let url = normalize_url(&s.url_input.text);
    if !url.is_empty() {
        fire(s, "/browser/navigate", serde_json::json!({ "url": url }));
    }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = Kit::neutral(true);

    let url_input = TextInput::new(&s.url_input)
        .width(None)
        .label("地址")
        .placeholder("输入网址，回车打开")
        .on_edit(|s: &mut State| &mut s.url_input)
        .on_submit(|s: &mut State, _tx: &mut Tx| open_url(s))
        .build(&k);

    let toolbar = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            Button::new("后退")
                .on_press(|s: &mut State| fire(s, "/browser/back", serde_json::json!({})))
                .build(&k),
        )
        .child(
            Button::new("前进")
                .on_press(|s: &mut State| fire(s, "/browser/forward", serde_json::json!({})))
                .build(&k),
        )
        .child(
            Button::new("刷新")
                .on_press(|s: &mut State| fire(s, "/browser/reload", serde_json::json!({})))
                .build(&k),
        )
        .child(
            Button::new("打开")
                .variant(ButtonVariant::Contrast)
                .on_press(|s: &mut State| open_url(s))
                .build(&k),
        )
        .child(
            Button::new("历史")
                .on_press(|s: &mut State| s.panel = if s.panel == 1 { 0 } else { 1 })
                .build(&k),
        )
        .child(
            Button::new("书签")
                .on_press(|s: &mut State| s.panel = if s.panel == 2 { 0 } else { 2 })
                .build(&k),
        )
        .child(
            Button::new("+收藏")
                .on_press(|s: &mut State| {
                    if !s.page_url.is_empty() {
                        let body = serde_json::json!({ "url": s.page_url.clone(), "title": s.page_title.clone() });
                        fire(s, "/browser/bookmarks", body);
                    }
                })
                .build(&k),
        );

    let status_text = if s.connected {
        format!(
            "{}  ·  {}  [{}]  ·  {:.0} fps  ·  会话{}  ·  协议 v{PROTOCOL_VERSION}",
            s.page_title, s.page_url, s.ready, s.fps, s.account
        )
    } else if s.error.is_empty() {
        "正在连接 S 端…".to_string()
    } else {
        s.error.clone()
    };
    let status_color = if s.connected {
        k.c.text_muted
    } else {
        k.c.danger.fg
    };
    let status = text(status_text.as_str()).color(status_color);

    let mut panel_col = col().w_full().gap(4.0);
    if s.panel == 1 {
        panel_col = panel_col.child(text("访问历史（点击跳转）").color(k.c.text_muted));
        for (title, url) in s.history.iter().rev().take(12) {
            let label = if title.is_empty() {
                url.clone()
            } else {
                format!("{title} · {url}")
            };
            let u = url.clone();
            panel_col = panel_col.child(
                Button::new(label.as_str())
                    .variant(ButtonVariant::Ghost)
                    .on_press(move |s: &mut State| {
                        fire(
                            s,
                            "/browser/navigate",
                            serde_json::json!({ "url": u.clone() }),
                        )
                    })
                    .build(&k),
            );
        }
        if s.history.is_empty() {
            panel_col = panel_col.child(text("暂无历史记录").color(k.c.text_muted));
        }
    } else if s.panel == 2 {
        panel_col = panel_col.child(text("书签（点击跳转）").color(k.c.text_muted));
        for (title, url) in s.bookmarks.iter().take(12) {
            let label = if title.is_empty() {
                url.clone()
            } else {
                format!("{title} · {url}")
            };
            let u1 = url.clone();
            let u2 = url.clone();
            panel_col = panel_col.child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        Button::new(label.as_str())
                            .variant(ButtonVariant::Ghost)
                            .on_press(move |s: &mut State| {
                                fire(
                                    s,
                                    "/browser/navigate",
                                    serde_json::json!({ "url": u1.clone() }),
                                )
                            })
                            .build(&k),
                    )
                    .child(
                        Button::new("删除")
                            .variant(ButtonVariant::Ghost)
                            .on_press(move |s: &mut State| {
                                fire(
                                    s,
                                    "/browser/bookmarks/remove",
                                    serde_json::json!({ "url": u2.clone() }),
                                )
                            })
                            .build(&k),
                    ),
            );
        }
        if s.bookmarks.is_empty() {
            panel_col =
                panel_col.child(text("暂无书签，点「+收藏」把当前页存进来").color(k.c.text_muted));
        }
    }

    let content = if s.has_shot {
        let sw = s.shot_w as f32;
        let sh = s.shot_h as f32;
        let scale = (1240.0 / sw).min(1.0);
        let dw = sw * scale;
        let dh = sh * scale;
        el().key("screen")
            .size(dw, dh)
            .radius(6.0)
            .pixels_fit(&s.pixels, SurfaceFit::Fit)
            .on_any_press(
                |s: &mut State, btn: PointerButton, p: PointerEvent, _tx: &mut Tx| {
                    if btn != PointerButton::Primary
                        || s.shot_w == 0
                        || s.shot_h == 0
                        || p.w <= 0.0
                        || p.h <= 0.0
                    {
                        return;
                    }
                    if p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h {
                        return;
                    }
                    let x = (p.x / p.w) as f64 * s.shot_w as f64;
                    let y = (p.y / p.h) as f64 * s.shot_h as f64;
                    fire(s, "/browser/click", serde_json::json!({ "x": x, "y": y }));
                },
            )
            .on_secondary_press_local(|s: &mut State, p: PointerEvent, _tx: &mut Tx| {
                if s.shot_w == 0 || s.shot_h == 0 || p.w <= 0.0 || p.h <= 0.0 {
                    return;
                }
                if p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h {
                    return;
                }
                let x = (p.x / p.w) as f64 * s.shot_w as f64;
                let y = (p.y / p.h) as f64 * s.shot_h as f64;
                fire(
                    s,
                    "/browser/right_click",
                    serde_json::json!({ "x": x, "y": y }),
                );
            })
            .on_wheel_handler(WheelHandler::new(
                |s: &mut State, ev: WheelEvent, _tx: &mut Tx| -> bool {
                    if s.shot_w == 0 || s.shot_h == 0 {
                        return false;
                    }
                    let scale = (1240.0 / s.shot_w as f32).min(1.0);
                    let dw = s.shot_w as f32 * scale;
                    let dh = s.shot_h as f32 * scale;
                    if ev.x < 0.0 || ev.y < 0.0 || ev.x > dw || ev.y > dh {
                        return false;
                    }
                    fire(
                        s,
                        "/browser/wheel",
                        serde_json::json!({
                            "x": (ev.x / scale) as f64,
                            "y": (ev.y / scale) as f64,
                            "delta_x": -(ev.dx as f64),
                            "delta_y": -(ev.dy as f64),
                        }),
                    );
                    true
                },
            ))
    } else {
        col()
            .w_full()
            .h(420.0)
            .center()
            .child(text("等待 S 端浏览器画面").color(k.c.text_muted))
    };

    let mut root = col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .padding(12.0)
        .gap(8.0)
        .child(url_input)
        .child(toolbar)
        .child(status);
    if s.panel != 0 {
        root = root.child(panel_col);
    }
    root.child(content)
}

fn main() {
    let spec = AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::new("VSM", (1280.0, 920.0), initial, view)
    };
    App::new(spec).run();
}

#[cfg(test)]
mod tests {
    use super::normalize_url;

    #[test]
    fn normalize_url_adds_scheme() {
        assert_eq!(normalize_url("example.com"), "https://example.com");
        assert_eq!(normalize_url("http://a.b/c"), "http://a.b/c");
        assert_eq!(normalize_url("   "), "");
    }
}
