//! vsm-client：C 端工作台骨架（Rune）。
//!
//! 现在只验证 Rune 能在 CI 里编译、链接并产出 exe；业务界面还没开始。

use rune::tok::{self, motion, type_};
use rune::{AppSpec, Cx, El, col, el, text};
use vsm_core::PROTOCOL_VERSION;

#[derive(Default)]
struct State {
    refreshes: u32,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let t = tok::theme(true);
    let title = text("VSM 工作台").font(type_::TITLE).color(t.text);
    let status_text = format!("协议 v{PROTOCOL_VERSION} · 已刷新 {} 次", s.refreshes);
    let status = text(status_text.as_str()).color(t.text);
    let refresh = el()
        .key("refresh")
        .role("button")
        .label("刷新")
        .focusable(true)
        .size(96.0, 32.0)
        .radius(6.0)
        .fill(tok::accent(0, true))
        .motion(motion::SNAPPY)
        .on_press(|s: &mut State| s.refreshes += 1)
        .child(text("刷新").color(t.bg));
    col()
        .w_full()
        .h_full()
        .center()
        .gap(16.0)
        .fill(t.bg)
        .child(title)
        .child(status)
        .child(refresh)
}

fn main() {
    rune::run(AppSpec::new("VSM", (960.0, 600.0), State::default, view));
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn pressing_refresh_counts_up() {
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(State::default(), view, (960.0, 600.0), env);
        rt.frame(0.0);
        let (x, y) = rt.find("refresh").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.refreshes, 1);
    }
}
