//! A lexer that takes longer than its budget on a file (NFR-SEC-2, ADR-0032).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use otworz_editor::{Class, Clock, LexerBudget};

use super::{Ui, color, color_of, pair};

/// Moves on by a second each time it is read, so that each run of a lexer seems to take
/// a second, twice what a screen may take. No wall-clock time is involved.
#[derive(Debug, Default)]
struct Slow(AtomicU64);

impl Clock for Slow {
    fn now(&self) -> Duration {
        Duration::from_secs(self.0.fetch_add(1, Relaxed))
    }
}

const NOTE: &str = "colours off: the Python lexer was too slow on this file";

// covers: NFR-SEC-2, FR-SYN-1, FR-EDIT-1, FR-FIND-1
#[test]
fn a_lexer_that_is_too_slow_loses_its_colours_but_not_the_file() {
    let text = "x = 'one'\n".repeat(500);
    let mut ui = Ui::with_file("slow.py", text.as_bytes());
    assert!(ui.view(|v| v.status()).ends_with("Python"));
    assert_eq!(color_of(&mut ui, "'one'"), color(Class::String));

    let budget = LexerBudget {
        clock: Arc::new(Slow::default()),
        ..LexerBudget::default()
    };
    ui.view(|v| v.session.as_ref().unwrap().set_lexer_budget(budget));
    ui.key("down");
    let status = ui.view(|v| v.status());
    assert_eq!(status.matches(NOTE).count(), 1, "{status}");
    assert!(status.ends_with("Python (colours off)"), "{status}");
    assert_eq!(color_of(&mut ui, "'one'"), None);

    // Editing, scrolling and finding go on, without colours, and the note is said once.
    ui.type_text("y");
    assert_eq!(ui.row(1), pair(2, "yx = 'one'"));
    ui.key("cmd-down");
    ui.key("cmd-up");
    ui.key("cmd-f");
    ui.type_text("one");
    assert!(ui.message().ends_with("/500"), "{}", ui.message());
    assert!(ui.view(|v| v.rows.iter().any(|r| !r.matches.is_empty())));
    assert_eq!(color_of(&mut ui, "'one'"), None);
    let status = ui.view(|v| v.status());
    assert!(!status.contains(NOTE), "{status}");
    assert!(status.ends_with("Python (colours off)"), "{status}");
}
