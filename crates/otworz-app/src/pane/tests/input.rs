//! Text that the system types: dead keys and input methods (ADR-0030).
//!
//! The off-screen window has no input methods, so these tests do what the system does:
//! they offer a key to the window first, then compose or commit through the input
//! handler of the pane.

use std::ops::Range;

use gpui::{Bounds, ElementInputHandler, InputHandler, KeyDownEvent, Modifiers};

use super::*;

impl Ui {
    /// Offers a key to the window, as the system does first. Returns whether the window
    /// used it, which a key that types must leave to the system.
    fn key_down(&mut self, keystroke: Keystroke) -> bool {
        let window: AnyWindowHandle = self.window.into();
        let event = PlatformInput::KeyDown(KeyDownEvent {
            keystroke,
            is_held: false,
            prefer_character_input: false,
        });
        let result = self
            .cx
            .update_window(window, |_, window, cx| window.dispatch_event(event, cx))
            .unwrap();
        !result.propagate
    }

    /// Calls the input handler of the pane as the system would.
    fn input<R>(
        &mut self,
        f: impl FnOnce(&mut dyn InputHandler, &mut gpui::Window, &mut gpui::App) -> R,
    ) -> R {
        let window = self.window;
        let pane = self.cx.update(|cx| {
            let tabs = window.read(cx).unwrap();
            tabs.active_pane().unwrap().clone()
        });
        let window: AnyWindowHandle = window.into();
        let result = self
            .cx
            .update_window(window, |_, window, cx| {
                let mut handler = ElementInputHandler::new(Bounds::default(), pane);
                f(&mut handler, window, cx)
            })
            .unwrap();
        self.settle();
        result
    }

    /// Text that is composed, as a dead key or an input method sends it.
    fn mark(&mut self, text: &str) {
        self.input(|h, window, cx| h.replace_and_mark_text_in_range(None, text, None, window, cx));
    }

    /// Text that is committed, in place of `range` of the text around the caret.
    fn insert(&mut self, range: Option<Range<usize>>, text: &str) {
        self.input(|h, window, cx| h.replace_text_in_range(range, text, window, cx));
    }

    /// Option+E on macOS: a dead key, which the system shows as a marked accent.
    fn dead_key(&mut self) {
        let key = Keystroke {
            key: "e".to_owned(),
            key_char: Some("´".to_owned()),
            modifiers: Modifiers::alt(),
        };
        assert!(!self.key_down(key), "the system composes it");
        self.mark("´");
    }

    /// The key after a dead key, which types `text`. As on the platforms, the window
    /// sees the key first and the input handler gets the text only if it is not used.
    fn finish(&mut self, key: &str, text: &str) {
        let key = Keystroke {
            key: key.to_owned(),
            key_char: Some(text.to_owned()),
            modifiers: Modifiers::default(),
        };
        let window: AnyWindowHandle = self.window.into();
        let typed = self
            .cx
            .update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx))
            .unwrap();
        assert!(typed);
        self.settle();
    }

    /// The row of the caret as it is painted, with what is composed.
    fn painted_row(&mut self) -> String {
        self.view(|v| {
            let row = v.shown_rows().find(|row| row.caret.is_some());
            row.map(|row| row.text.to_string()).unwrap_or_default()
        })
    }
}

// covers: FR-EDIT-1, FR-EDIT-5
#[test]
fn a_dead_key_and_the_next_key_type_one_character() {
    let mut ui = Ui::with_file("note.txt", b"caf\n");
    ui.key("end");
    let before = ui.painted_caret_after(300).unwrap();
    ui.dead_key();
    assert_eq!(ui.painted_row(), "caf´", "shown at the caret");
    assert_eq!(ui.row(0), pair(1, "caf"), "but not in the document");
    assert!(!ui.view(|v| v.modified));
    let after = ui.painted_caret_after(300).unwrap();
    assert!(after.0 > before.0, "after the accent: {before:?} {after:?}");
    assert_eq!(ui.input(|h, w, cx| h.marked_text_range(w, cx)), Some(3..4));

    ui.finish("e", "é");
    assert_eq!(ui.row(0), pair(1, "café"), "once");
    assert_eq!(ui.painted_row(), "café");
    assert_eq!(ui.input(|h, w, cx| h.marked_text_range(w, cx)), None);
    ui.key("cmd-s");
    assert_eq!(on_disk(&ui), "café\n".as_bytes());

    // Keys that do not type are still the window's, and typing still types once.
    let undo = Keystroke::parse(on_this_os("cmd-z")).unwrap();
    assert!(ui.key_down(undo));
    ui.settle();
    assert_eq!(ui.row(0), pair(1, "caf"));
    let plain = Keystroke::parse("x").unwrap().with_simulated_ime();
    assert!(!ui.key_down(plain), "left to the system");
    ui.type_text("x");
    assert_eq!(ui.row(0), pair(1, "cafx"));
}

// covers: FR-EDIT-5
#[test]
fn composed_text_is_replaced_until_it_is_committed() {
    let mut ui = Ui::with_file("note.txt", b"ab\n");
    ui.key("right");
    // Romaji, as a Japanese input method composes it.
    for marked in ["k", "ka", "か"] {
        ui.mark(marked);
    }
    assert_eq!(ui.painted_row(), "aかb");
    assert_eq!(ui.row(0), pair(1, "ab"));
    let range = |ui: &mut Ui| ui.input(|h, w, cx| h.selected_text_range(false, w, cx).unwrap());
    assert_eq!(range(&mut ui).range, 2..2, "after the composition");
    let text = ui.input(|h, w, cx| h.text_for_range(0..3, &mut None, w, cx));
    assert_eq!(text.as_deref(), Some("aかb"));
    ui.frame("");
    ui.insert(None, "か");
    assert_eq!(ui.row(0), pair(1, "aかb"));

    // Escape or Backspace cancel a dead key: nothing is typed.
    ui.dead_key();
    ui.mark("");
    assert_eq!(ui.painted_row(), "aかb");
    assert_eq!(ui.row(0), pair(1, "aかb"));

    // A selection is replaced by what is composed, and then by what is committed.
    ui.key("shift-left");
    assert_eq!(range(&mut ui).range, 1..2);
    ui.dead_key();
    assert_eq!(ui.painted_row(), "a´b");
    ui.finish("e", "é");
    assert_eq!(ui.row(0), pair(1, "aéb"));

    // The accent menu of macOS replaces the character before the caret.
    ui.type_text("e");
    ui.insert(Some(2..3), "ê");
    assert_eq!(ui.row(0), pair(1, "aéêb"));

    // Clicking elsewhere keeps what is composed.
    ui.dead_key();
    ui.input(|h, w, cx| h.unmark_text(w, cx));
    assert_eq!(ui.row(0), pair(1, "aéê´b"));
}

// covers: FR-EDIT-5, FR-ENC-4
#[test]
fn a_dead_key_types_in_a_one_byte_charset() {
    let mut ui = Ui::with_file("old.txt", b"Caf\xe9 cr\xe8me\n");
    ui.menu(Place::Charset);
    ui.type_text("w");
    ui.key("enter");
    assert_eq!(ui.row(0), pair(1, "Café crème"));
    let details = ui.view(|v| v.details_text());
    assert!(details.contains("Windows-1252"), "{details}");
    ui.key("end");
    ui.dead_key();
    ui.finish("e", "é");
    assert_eq!(ui.row(0), pair(1, "Café crèmeé"));
    ui.key("cmd-s");
    assert_eq!(on_disk(&ui), b"Caf\xe9 cr\xe8me\xe9\n");
}

// covers: FR-EDIT-5, FR-FIND-1
#[test]
fn the_find_bar_takes_composed_characters() {
    let mut ui = Ui::with_file("note.txt", "cafe café\n".as_bytes());
    ui.key("cmd-f");
    ui.type_text("caf");
    ui.dead_key();
    ui.frame("");
    assert_eq!(
        ui.bar_text().as_deref(),
        Some("caf"),
        "not in the field yet"
    );
    assert_eq!(ui.painted_row(), "cafe café", "nor in the text");
    ui.finish("e", "é");
    assert_eq!(ui.bar_text().as_deref(), Some("café"));
    assert_eq!(ui.marked(), pair(1, "café"));
    assert_eq!(ui.row(0), pair(1, "cafe café"));
}

// covers: FR-EDIT-5
#[test]
fn cjk_ime_chinese_korean_japanese_and_surrogate_offsets() {
    // Prefix includes a surrogate-pair emoji (2 UTF-16 code units) before the caret.
    let mut ui = Ui::with_file("cjk.txt", "🎉 \n".as_bytes());
    ui.key("end");
    // "🎉 " is 3 UTF-16 code units (2 for 🎉 + 1 for space).
    let sel = ui.input(|h, w, cx| h.selected_text_range(false, w, cx).unwrap());
    assert_eq!(sel.range, 3..3);

    // Chinese Pinyin multi-syllable composition + candidate window bounds.
    for stage in ["n", "ni", "nihao", "你好"] {
        ui.mark(stage);
    }
    assert_eq!(ui.painted_row(), "🎉 你好");
    assert_eq!(ui.input(|h, w, cx| h.marked_text_range(w, cx)), Some(3..5));
    let bounds = ui.input(|h, w, cx| h.bounds_for_range(3..5, w, cx));
    assert!(bounds.is_some());
    ui.insert(None, "你好");
    assert_eq!(ui.row(0), pair(1, "🎉 你好"));

    // Korean Hangul syllable composition committed via unmark_text (e.g. clicking away).
    for stage in ["ㅎ", "하", "한", "한ㄱ", "한글"] {
        ui.mark(stage);
    }
    assert_eq!(ui.painted_row(), "🎉 你好한글");
    ui.input(|h, w, cx| h.unmark_text(w, cx));
    assert_eq!(ui.row(0), pair(1, "🎉 你好한글"));

    // Japanese composition with inner caret offset (between 漢 and 字).
    ui.input(|h, w, cx| {
        h.replace_and_mark_text_in_range(None, "漢字", Some(1..1), w, cx);
    });
    let sel = ui.input(|h, w, cx| h.selected_text_range(false, w, cx).unwrap());
    assert_eq!(sel.range, 8..8, "3 (prefix) + 2 (你好) + 2 (한글) + 1 (漢)");
    ui.insert(None, "漢字");
    assert_eq!(ui.row(0), pair(1, "🎉 你好한글漢字"));
}
