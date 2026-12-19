//! The colours of the window, dark or light as chosen in the settings (FR-UI-10).
//!
//! Every colour the window draws is here, so that a theme cannot miss one. The dark theme
//! keeps the colours the window had before themes; the light one follows them part by
//! part, with the syntax colours of the common light editor themes.

use gpui::{App, Global, WindowAppearance};
use otworz_editor::{COLUMN_CLASSES, Class};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeName {
    #[default]
    Dark,
    Light,
    /// Follows the OS light or dark appearance (FR-UI-5).
    System,
}

impl ThemeName {
    pub const ALL: [Self; 3] = [Self::Dark, Self::Light, Self::System];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "System",
        }
    }

    /// As it is written in the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::System => "system",
        }
    }

    pub fn resolve(self, system_light: bool) -> &'static Theme {
        match self {
            Self::Dark => &DARK,
            Self::Light => &LIGHT,
            Self::System => {
                if system_light {
                    &LIGHT
                } else {
                    &DARK
                }
            }
        }
    }
}

/// Whether the OS appearance is currently light, for [`ThemeName::System`] (FR-UI-5).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemAppearance(pub bool);

impl Global for SystemAppearance {}

pub fn set_system_appearance(appearance: WindowAppearance, cx: &mut App) {
    let is_light = matches!(
        appearance,
        WindowAppearance::Light | WindowAppearance::VibrantLight
    );
    cx.set_global(SystemAppearance(is_light));
}

pub fn system_is_light(cx: &App) -> bool {
    cx.try_global::<SystemAppearance>().is_some_and(|a| a.0)
}

/// Colours as `0xrrggbb`, or `0xrrggbbaa` where the name says so.
#[derive(Debug)]
pub struct Theme {
    /// The title bar and the status bar, black in the dark theme as in Fleet (FR-UI-9).
    pub bar: u32,
    pub bar_text: u32,
    /// Over the bars, with alpha: a button under the mouse, and text that matters less.
    pub bar_hover_alpha: u32,
    pub bar_faint_alpha: u32,
    /// The status bar while something fails, and its text.
    pub failing: u32,
    pub failing_text: u32,

    pub tab_bar: u32,
    pub tab_active: u32,
    /// Above the active tab.
    pub tab_line: u32,
    pub tab_text: u32,
    pub tab_dim: u32,
    pub tab_hover: u32,

    pub background: u32,
    pub text: u32,
    pub line_number: u32,
    pub track: u32,
    pub thumb: u32,
    pub matched: u32,
    pub current_match: u32,
    pub marked_row: u32,
    pub current_line: u32,
    pub bracket: u32,
    pub word_occurrence: u32,
    pub whitespace: u32,
    pub selection: u32,
    pub caret: u32,
    pub invalid: u32,

    /// The find and go-to bar.
    pub find_bar: u32,
    pub find_cursor: u32,
    pub find_problem: u32,

    pub menu: u32,
    pub menu_border: u32,
    pub menu_chosen: u32,
    pub menu_faint: u32,

    /// The question about saving.
    pub question: u32,
    pub button: u32,
    pub chosen_button: u32,

    pub syntax: Syntax,
}

#[derive(Debug)]
pub struct Syntax {
    pub keyword: u32,
    pub builtin: u32,
    pub constant: u32,
    pub definition: u32,
    pub string: u32,
    pub key: u32,
    pub number: u32,
    pub comment: u32,
    pub punctuation: u32,
    pub link: u32,
    pub heading: u32,
    /// The first column looks like plain text.
    pub columns: [Option<u32>; COLUMN_CLASSES as usize],
}

pub static DARK: Theme = Theme {
    bar: 0x000000,
    bar_text: 0xcccccc,
    bar_hover_alpha: 0xffff_ff30,
    bar_faint_alpha: 0xffff_ffa0,
    failing: 0xa1260d,
    failing_text: 0xcccccc,
    tab_bar: 0x252526,
    tab_active: 0x1e1e1e,
    tab_line: 0x007acc,
    tab_text: 0xffffff,
    tab_dim: 0x9d9d9d,
    tab_hover: 0x3c3c3c,
    background: 0x1e1e1e,
    text: 0xd4d4d4,
    line_number: 0x6e7681,
    track: 0x252526,
    thumb: 0x5a5d5e,
    matched: 0x5c3b1e,
    current_match: 0xa8601a,
    marked_row: 0x2f3337,
    current_line: 0x262626,
    bracket: 0x4b4b4b,
    word_occurrence: 0x3a3d41,
    whitespace: 0x525252,
    selection: 0x264f78,
    caret: 0xaeafad,
    invalid: 0xf44747,
    find_bar: 0x2d2d2d,
    find_cursor: 0xffffff,
    find_problem: 0xf48771,
    menu: 0x2b2d30,
    menu_border: 0x43454a,
    menu_chosen: 0x264f78,
    menu_faint: 0xa8adb5,
    question: 0x3a3000,
    button: 0x4d4d4d,
    chosen_button: 0x0e639c,
    syntax: Syntax {
        keyword: 0xc586c0,
        builtin: 0x4ec9b0,
        constant: 0x569cd6,
        definition: 0xdcdcaa,
        string: 0xce9178,
        key: 0x9cdcfe,
        number: 0xb5cea8,
        comment: 0x6a9955,
        punctuation: 0xa0a0a0,
        link: 0x3794ff,
        heading: 0x569cd6,
        columns: [
            None,
            Some(0x9cdcfe),
            Some(0xce9178),
            Some(0xb5cea8),
            Some(0xdcdcaa),
            Some(0xc586c0),
        ],
    },
};

pub static LIGHT: Theme = Theme {
    bar: 0xebebeb,
    bar_text: 0x333333,
    bar_hover_alpha: 0x0000_0018,
    bar_faint_alpha: 0x0000_0090,
    failing: 0xc4314b,
    failing_text: 0xffffff,
    tab_bar: 0xf3f3f3,
    tab_active: 0xffffff,
    tab_line: 0x005fb8,
    tab_text: 0x1f1f1f,
    tab_dim: 0x6f6f6f,
    tab_hover: 0xdcdcdc,
    background: 0xffffff,
    text: 0x1f1f1f,
    line_number: 0x8c8c8c,
    track: 0xf3f3f3,
    thumb: 0xc4c4c4,
    matched: 0xfbe0c3,
    current_match: 0xf5b56e,
    marked_row: 0xeef2f7,
    current_line: 0xf4f6f9,
    bracket: 0xd0d7de,
    word_occurrence: 0xe4edf7,
    whitespace: 0xb8bec6,
    selection: 0xadd6ff,
    caret: 0x1f1f1f,
    invalid: 0xcd3131,
    find_bar: 0xececec,
    find_cursor: 0x000000,
    find_problem: 0xc72e0f,
    menu: 0xffffff,
    menu_border: 0xcfcfcf,
    menu_chosen: 0xcce3fb,
    menu_faint: 0x6b6f76,
    question: 0xfff4c2,
    button: 0xdedede,
    chosen_button: 0xa9cdf5,
    syntax: Syntax {
        keyword: 0xaf00db,
        builtin: 0x267f99,
        constant: 0x0000ff,
        definition: 0x795e26,
        string: 0xa31515,
        key: 0x001080,
        number: 0x098658,
        comment: 0x008000,
        punctuation: 0x6e6e6e,
        link: 0x006ab1,
        heading: 0x0000ff,
        columns: [
            None,
            Some(0x001080),
            Some(0xa31515),
            Some(0x098658),
            Some(0x795e26),
            Some(0xaf00db),
        ],
    },
};

/// How a token is drawn. Bold and italic letters of the monospaced fonts are as wide as
/// the regular ones, so the caret stays where the text is (ADR-0021).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub color: Option<u32>,
    pub bold: bool,
    pub italic: bool,
}

impl Look {
    const fn color(color: u32) -> Self {
        Self {
            color: Some(color),
            bold: false,
            italic: false,
        }
    }
}

/// What a part of a row is: a token, or bytes that are not valid in the charset. The
/// colour comes from the theme when the row is drawn, so a new theme needs no new rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paint {
    Token(Class),
    Whitespace,
    Invalid,
}

impl Theme {
    pub fn paint(&self, paint: Paint) -> Option<Look> {
        match paint {
            Paint::Token(class) => self.look(class),
            Paint::Whitespace => Some(Look::color(self.whitespace)),
            Paint::Invalid => Some(Look::color(self.invalid)),
        }
    }

    pub fn look(&self, class: Class) -> Option<Look> {
        let s = &self.syntax;
        let color = match class {
            Class::Keyword => s.keyword,
            Class::Builtin => s.builtin,
            Class::Constant => s.constant,
            Class::Definition => s.definition,
            Class::String => s.string,
            Class::Key => s.key,
            Class::Number => s.number,
            Class::Comment => s.comment,
            Class::Punctuation => s.punctuation,
            Class::Link => s.link,
            Class::Column(n) => return s.columns[usize::from(n % COLUMN_CLASSES)].map(Look::color),
            Class::Heading => {
                return Some(Look {
                    bold: true,
                    ..Look::color(s.heading)
                });
            }
            Class::Strong => {
                return Some(Look {
                    bold: true,
                    ..Look::default()
                });
            }
            Class::Emphasis => {
                return Some(Look {
                    italic: true,
                    ..Look::default()
                });
            }
        };
        Some(Look::color(color))
    }
}
