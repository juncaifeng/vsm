//! vsm-poc：C 端风险点验证台。
//!
//! 三个标签页，分别验证写业务界面之前必须先确认的三件事：
//! - 输入法：Windows 上的中文 IME（候选窗位置、预编辑、上屏、退格、换行）。
//! - 表格：rune-kit 的 Table 在十万行下的虚拟滚动与排序。
//! - 视频：从 URL 播放，验代理回源这条路。
//!
//! 视频默认播公开样片，点播放才开始拉流。用环境变量 VSM_POC_VIDEO 换成自己代理的
//! 地址；代理必须同源或带 CORS，鉴权参数放 query，不能放 header（media 元素发不了）。

use std::borrow::Cow;
use std::time::Duration;

use rune::tok::type_;
use rune::{
    Align, App, AppSpec, Cx, El, MediaSource, Player, PlayerState, SurfaceFit, TextEdit, Tx, Waker,
    col, el, row, text,
};
use rune_kit::{
    Button, ButtonVariant, Cell, Kit, SortDir, Table, TableColumn, TableState, TextArea, TextInput,
};

/// 公开样片；换代理地址时不用改代码。
const DEFAULT_VIDEO: &str =
    "https://commondatastorage.googleapis.com/gtv-videos-bucket/sample/ForBiggerBlazes.mp4";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Ime,
    Table,
    Video,
}

struct Row {
    id: String,
    account: String,
    platform: &'static str,
    followers: u64,
    alive: bool,
}

struct State {
    page: Page,
    line: TextEdit,
    note: TextEdit,
    cleared: u32,
    rows: Vec<Row>,
    table: TableState,
    clip: Player,
}

fn make_rows() -> Vec<Row> {
    let platforms = ["抖音", "快手", "小红书", "视频号", "B 站"];
    (0..100_000)
        .map(|i| Row {
            id: format!("acc-{i}"),
            account: format!("运营号 {i:06}"),
            platform: platforms[i % platforms.len()],
            followers: (i as u64 * 7919) % 4_000_000,
            alive: i % 17 != 0,
        })
        .collect()
}

fn player() -> Player {
    let url = std::env::var("VSM_POC_VIDEO").unwrap_or_else(|_| DEFAULT_VIDEO.to_string());
    let source: MediaSource = url.into();
    let clip = Player::new(source);
    clip.set_looping(true);
    clip
}

fn state() -> State {
    let mut s = State {
        page: Page::Ime,
        line: TextEdit::default(),
        note: TextEdit::default(),
        cleared: 0,
        rows: make_rows(),
        table: TableState::new(),
        clip: player(),
    };
    s.table.set_sort("account", SortDir::Ascending);
    sort(&mut s, "account", SortDir::Ascending);
    s
}

fn sort(s: &mut State, col: &str, dir: SortDir) {
    let by = |a: &Row, b: &Row| match col {
        "platform" => a.platform.cmp(b.platform),
        "followers" => a.followers.cmp(&b.followers),
        _ => a.account.cmp(&b.account),
    };
    s.rows.sort_by(|a, b| dir.apply(by(a, b)));
}

fn thousands(n: u64) -> String {
    let d = n.to_string();
    d.chars()
        .enumerate()
        .fold(String::new(), |mut out, (i, ch)| {
            if i > 0 && (d.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(ch);
            out
        })
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = Kit::neutral(true);
    let tabs = row()
        .gap(8.0)
        .child(tab(&k, "输入法", Page::Ime, s.page))
        .child(tab(&k, "表格", Page::Table, s.page))
        .child(tab(&k, "视频", Page::Video, s.page));
    let body = match s.page {
        Page::Ime => ime_page(s, &k),
        Page::Table => table_page(s, &k),
        Page::Video => video_page(s, &k),
    };
    col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .padding(16.0)
        .gap(12.0)
        .child(tabs)
        .child(body)
}

fn tab(k: &Kit, label: &'static str, page: Page, current: Page) -> El {
    let active = page == current;
    Button::new(label)
        .variant(if active {
            ButtonVariant::Contrast
        } else {
            ButtonVariant::Ghost
        })
        .on_press(move |s: &mut State| s.page = page)
        .build(k)
}

fn ime_page(s: &State, k: &Kit) -> El {
    let line_stat = format!(
        "字符 {} · 字节 {}",
        s.line.text.chars().count(),
        s.line.text.len()
    );
    let note_stat = format!(
        "字符 {} · 字节 {}",
        s.note.text.chars().count(),
        s.note.text.len()
    );
    let cleared_stat = format!("已清空 {} 次", s.cleared);

    col()
        .w_full()
        .gap(10.0)
        .child(text("中文输入法").font(type_::TITLE).color(k.c.text_base))
        .child(text("单行").color(k.c.text_muted))
        .child(
            TextInput::new(&s.line)
                .width(None)
                .label("单行输入")
                .placeholder("用输入法打中文")
                .on_edit(|s: &mut State| &mut s.line)
                .build(k),
        )
        .child(text(line_stat.as_str()).color(k.c.text_muted))
        .child(text("多行").color(k.c.text_muted))
        .child(
            TextArea::new(&s.note)
                .width(None)
                .rows(6)
                .label("多行输入")
                .placeholder("用输入法打中文，回车换行")
                .on_edit(|s: &mut State| &mut s.note)
                .build(k),
        )
        .child(text(note_stat.as_str()).color(k.c.text_muted))
        .child(
            Button::new("清空")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut State| {
                    s.line = TextEdit::default();
                    s.note = TextEdit::default();
                    s.cleared += 1;
                })
                .build(k),
        )
        .child(text(cleared_stat.as_str()).color(k.c.text_muted))
}

fn table_page(s: &State, k: &Kit) -> El {
    let table = Table::new(
        |s: &State| &s.table,
        |s: &mut State| &mut s.table,
        |s: &State| s.rows.len(),
        |s: &State, i| Cow::Borrowed(s.rows[i].id.as_str()),
    )
    .name("账号")
    .column(
        TableColumn::new("account", "账号")
            .flex(2.0)
            .min(160.0)
            .sortable(),
    )
    .column(TableColumn::new("platform", "平台").width(90.0).sortable())
    .column(
        TableColumn::new("followers", "粉丝")
            .width(110.0)
            .align(Align::End)
            .sortable(),
    )
    .column(TableColumn::new("alive", "状态").width(70.0))
    .cell(|s: &State, i, col| {
        let r = &s.rows[i];
        match col {
            "account" => Cell::text(&r.account),
            "platform" => Cell::text(r.platform).muted(),
            "followers" => Cell::text(thousands(r.followers)).mono(),
            _ => Cell::text(if r.alive { "正常" } else { "风控" }).muted(),
        }
    })
    .on_sort(|s: &mut State, col, dir, _| sort(s, col, dir))
    .zebra(true)
    .build(s, k)
    .grow(1.0)
    .min_h(0.0);

    let stat = format!(
        "{} 行 · 选中 {}",
        thousands(s.rows.len() as u64),
        s.table.selected_len()
    );
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(
            text("十万行 · 点表头排序")
                .font(type_::TITLE)
                .color(k.c.text_base),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .radius(k.radius.md)
                .fill(k.c.bg_base)
                .clip_rounded(k.radius.md)
                .child(table),
        )
        .child(text(stat.as_str()).color(k.c.text_muted))
}

fn video_page(s: &State, k: &Kit) -> El {
    let status = match s.clip.state() {
        PlayerState::Loading => "加载中".to_string(),
        PlayerState::Playing => "播放中".to_string(),
        PlayerState::Ready => "就绪，点播放开始拉流".to_string(),
        PlayerState::Ended => "播完".to_string(),
        PlayerState::Failed(e) => format!("失败：{e}"),
        _ => String::new(),
    };
    let position = match s.clip.duration().filter(|d| *d > 0.0) {
        Some(dur) => format!("{:.2} / {dur:.2} s", s.clip.time()),
        None => String::new(),
    };
    let (w, h) = s.clip.natural_size().unwrap_or((16, 9));
    let frame = el()
        .key("video")
        .w(480.0)
        .h(480.0 * h as f32 / w as f32)
        .radius(8.0)
        .video(&s.clip, SurfaceFit::Fit);

    col()
        .w_full()
        .gap(10.0)
        .child(
            text("视频经代理播放")
                .font(type_::TITLE)
                .color(k.c.text_base),
        )
        .child(text("VSM_POC_VIDEO 可换成代理地址").color(k.c.text_muted))
        .child(frame)
        .child(
            Button::new(if s.clip.is_playing() {
                "暂停"
            } else {
                "播放"
            })
            .variant(ButtonVariant::Contrast)
            .on_press(|s: &mut State| {
                if s.clip.is_playing() {
                    s.clip.pause()
                } else {
                    s.clip.play()
                }
            })
            .build(k),
        )
        .child(text(status.as_str()).color(k.c.text_muted))
        .child(text(position.as_str()).color(k.c.text_muted))
}

fn setup(s: &mut State, waker: Waker) {
    s.clip.set_waker(waker);
}

fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
    let busy = s.clip.is_playing() || s.clip.is_seeking();
    if busy {
        tx.wake_after(Duration::from_millis(33));
    }
    busy
}

fn main() {
    let spec = AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::new("vsm-poc", (860.0, 600.0), state, view)
    };
    App::new(spec).run();
}
