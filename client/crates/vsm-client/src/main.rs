//! vsm-client：C 端工作台。
//!
//! 中心化浏览器：S 端跑真实浏览器内核，这里只显示它给的状态和截图，
//! 把点击、输入这类动作发回去。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::{
    App, AppSpec, Cx, El, Pixels, PointerButton, PointerEvent, SurfaceFit, TextEdit, Tx, Waker,
    col, el, row, text,
};
use rune_kit::{Button, ButtonVariant, Kit, TextInput};
use vsm_core::PROTOCOL_VERSION;

#[derive(Default)]
struct Shared {
    seq: u64,
    shot_seq: u64,
    connected: bool,
    error: String,
    url: String,
    title: String,
    ready: String,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

struct State {
    base: String,
    url_input: TextEdit,
    pixels: Pixels,
    shared: Arc<Mutex<Shared>>,
    applied_seq: u64,
    applied_shot: u64,
    connected: bool,
    error: String,
    page_url: String,
    page_title: String,
    ready: String,
    shot_w: u32,
    shot_h: u32,
    has_shot: bool,
}

fn initial() -> State {
    let base =
        std::env::var("VSM_SERVER_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
    State {
        base,
        url_input: TextEdit::default(),
        pixels: Pixels::new(),
        shared: Arc::new(Mutex::new(Shared::default())),
        applied_seq: 0,
        applied_shot: 0,
        connected: false,
        error: String::new(),
        page_url: String::new(),
        page_title: String::new(),
        ready: String::new(),
        shot_w: 0,
        shot_h: 0,
        has_shot: false,
    }
}

fn setup(s: &mut State, waker: Waker) {
    let shared = s.shared.clone();
    let base = s.base.clone();
    std::thread::spawn(move || worker(base, shared, waker));
}

/// 后台线程：轮询 S 端的状态和截图，解码成 RGBA 后交给 poll 应用到 State。
fn worker(base: String, shared: Arc<Mutex<Shared>>, waker: Waker) {
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(2000))
        .build()
    {
        Ok(c) => c,
        Err(_) => reqwest::blocking::Client::new(),
    };
    let state_url = format!("{base}/api/v1/accounts/1/browser/state");
    let shot_url = format!("{base}/api/v1/accounts/1/browser/screenshot");
    loop {
        let mut connected = false;
        let mut error = String::new();
        let mut url = String::new();
        let mut title = String::new();
        let mut ready = String::new();
        let mut shot: Option<(u32, u32, Vec<u8>)> = None;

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

        if connected {
            if let Ok(resp) = client.get(&shot_url).send() {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes() {
                        if let Ok(img) = image::load_from_memory(&bytes) {
                            let rgba = img.to_rgba8();
                            let (w, h) = rgba.dimensions();
                            shot = Some((w, h, rgba.into_raw()));
                        }
                    }
                }
            }
        }

        {
            let mut g = shared.lock().unwrap();
            g.connected = connected;
            g.error = error;
            g.url = url;
            g.title = title;
            g.ready = ready;
            if let Some((w, h, raw)) = shot {
                g.width = w;
                g.height = h;
                g.rgba = raw;
                g.shot_seq += 1;
            }
            g.seq += 1;
        }
        waker.as_ref()();
        std::thread::sleep(Duration::from_millis(450));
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

fn post(base: &str, path: &str, body: serde_json::Value) {
    let client = reqwest::blocking::Client::new();
    let url = format!("{base}/api/v1/accounts/1{path}");
    let _ = client.post(url).json(&body).send();
}

fn fire(s: &State, path: &'static str, body: serde_json::Value) {
    let base = s.base.clone();
    std::thread::spawn(move || post(&base, path, body));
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
        );

    let status_text = if s.connected {
        format!(
            "{}  ·  {}  [{}]  ·  协议 v{PROTOCOL_VERSION}",
            s.page_title, s.page_url, s.ready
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
    } else {
        col()
            .w_full()
            .h(420.0)
            .center()
            .child(text("等待 S 端浏览器截图").color(k.c.text_muted))
    };

    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .padding(12.0)
        .gap(8.0)
        .child(url_input)
        .child(toolbar)
        .child(status)
        .child(content)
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
