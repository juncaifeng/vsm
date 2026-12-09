//! vsm-poc：C 端风险点验证台。
//!
//! 第一批只验中文输入法（IME）。这件事决定运营人员能不能正常打字发评论和私信，
//! 所以在写业务界面之前先确认。
//!
//! 验证方式：用输入法在两个框里打中文，看候选窗位置、预编辑（preedit）下划线、
//! 上屏时机、回车换行和退格。预编辑文本在提交前不进入 `TextEdit::text`，
//! 所以下面的字符数在拼音阶段不会变，上屏之后才跳。

use rune::tok::type_;
use rune::{AppSpec, Cx, El, TextEdit, col, text};
use rune_kit::{Button, ButtonVariant, Kit, TextArea, TextInput};

#[derive(Default)]
struct State {
    line: TextEdit,
    note: TextEdit,
    cleared: u32,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = Kit::neutral(true);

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
        .h_full()
        .fill(k.c.page)
        .padding(20.0)
        .gap(10.0)
        .child(
            text("vsm-poc · 中文输入法")
                .font(type_::TITLE)
                .color(k.c.text_base),
        )
        .child(text("单行").color(k.c.text_muted))
        .child(
            TextInput::new(&s.line)
                .width(None)
                .label("单行输入")
                .placeholder("用输入法打中文")
                .on_edit(|s: &mut State| &mut s.line)
                .build(&k),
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
                .build(&k),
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
                .build(&k),
        )
        .child(text(cleared_stat.as_str()).color(k.c.text_muted))
}

fn main() {
    rune::run(AppSpec::new(
        "vsm-poc",
        (720.0, 520.0),
        State::default,
        view,
    ));
}
