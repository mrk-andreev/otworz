//! Syntax highlighting with hand-written, resumable lexers (ADR-0013).
//!
//! Each lexer is a byte-level state machine. It can stop after any byte, not only at the
//! end of a line, because a file may be one line of many gigabytes. Its [`State`] takes
//! at most 8 bytes, so it can be stored in line-index checkpoints.
//!
//! Every lexer looks at each byte a bounded number of times, whatever the input is.

mod asciidoc;
mod code;
mod css;
mod csv;
mod html;
mod json;
mod latex;
mod log;
mod markdown;
mod markup;
mod org;
mod python;
mod roff;
mod rst;
mod shell;
mod sql;
mod toml;
mod words;
mod yaml;

use std::ffi::OsStr;
use std::ops::Range;
use std::path::Path;

/// Columns of a table are told apart by this many classes, which then repeat.
pub const COLUMN_CLASSES: u8 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    AsciiDoc,
    C,
    Cpp,
    CSharp,
    Css,
    Csv {
        separator: u8,
    },
    Html,
    Java,
    JavaScript,
    Json,
    /// LaTeX and TeX.
    Latex,
    /// Log files (M6).
    Log,
    Markdown,
    /// Markdown with JSX and JavaScript.
    Mdx,
    /// Emacs' Org mode.
    Org,
    Python,
    /// Man pages.
    Roff,
    /// reStructuredText.
    Rst,
    Shell,
    Sql {
        /// A backslash escapes a quote, as in MySQL.
        backslashes: bool,
    },
    /// TOML configuration files (M6).
    Toml,
    TypeScript,
    Xml,
    Yaml,
}

/// What a piece of text is. Text without a token has no class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Keyword,
    /// A name that the language predefines, such as `print`.
    Builtin,
    /// A value that is a word, such as `true`.
    Constant,
    /// The name in a definition.
    Definition,
    String,
    /// The name of something that has a value, such as a JSON member, an HTML attribute
    /// or a shell variable.
    Key,
    Number,
    Comment,
    Punctuation,
    /// A table field, with its column modulo [`COLUMN_CLASSES`].
    Column(u8),
    /// The title of a section of prose.
    Heading,
    /// Strong importance, usually drawn bold.
    Strong,
    /// Stress, usually drawn in italics.
    Emphasis,
    /// The text or the address of a link.
    Link,
}

/// How a language writes a comment on a line (FR-EDIT-9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentSyntax {
    /// A prefix before the commented text, such as `//` or `#`.
    Line(&'static str),
    /// A pair around the commented text, for languages without line comments.
    Block(&'static str, &'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub range: Range<usize>,
    pub class: Class,
}

/// Where a lexer is after some byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State(Inner);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inner {
    AsciiDoc(asciidoc::State),
    Code(code::State),
    Css(css::State),
    Html(html::State),
    Shell(shell::State),
    Sql(sql::State),
    Csv(csv::State),
    Json(json::State),
    Latex(latex::State),
    Log(log::State),
    Markdown(markdown::State),
    Org(org::State),
    Python(python::State),
    Roff(roff::State),
    Rst(rst::State),
    Toml(toml::State),
    Yaml(yaml::State),
}

impl Language {
    /// Every supported language, in display order, for manual selection (FR-SYN-3).
    pub const ALL: &'static [Self] = &[
        Self::AsciiDoc,
        Self::C,
        Self::Cpp,
        Self::CSharp,
        Self::Css,
        Self::Csv { separator: b',' },
        Self::Csv { separator: b'\t' },
        Self::Html,
        Self::Java,
        Self::JavaScript,
        Self::Json,
        Self::Latex,
        Self::Log,
        Self::Markdown,
        Self::Mdx,
        Self::Org,
        Self::Python,
        Self::Roff,
        Self::Rst,
        Self::Shell,
        Self::Sql { backslashes: false },
        Self::Toml,
        Self::TypeScript,
        Self::Xml,
        Self::Yaml,
    ];

    /// Decides by the file name, then by a `#!` line (FR-SYN-3). `head` is the start of
    /// the file, and tells apart dialects.
    #[must_use]
    pub fn detect(path: &Path, head: &[u8]) -> Option<Self> {
        let extension = path.extension().and_then(OsStr::to_str);
        let extension = extension.unwrap_or_default().to_ascii_lowercase();
        match extension.as_str() {
            "csv" => Some(Self::Csv {
                separator: csv::separator(head),
            }),
            "tsv" | "tab" => Some(Self::Csv { separator: b'\t' }),
            "json" | "jsonl" | "ndjson" | "geojson" | "ipynb" => Some(Self::Json),
            "py" | "pyi" | "pyw" => Some(Self::Python),
            "java" => Some(Self::Java),
            "c" => Some(Self::C),
            "h" if is_cpp_header(head) => Some(Self::Cpp),
            "h" => Some(Self::C),
            "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "h++" | "ipp" | "inl" => {
                Some(Self::Cpp)
            }
            "cs" | "csx" => Some(Self::CSharp),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            // Films can have this extension too.
            "ts" if head.contains(&0) => None,
            "ts" | "mts" | "cts" | "tsx" => Some(Self::TypeScript),
            "sql" => Some(Self::Sql {
                backslashes: sql::has_backslashes(head),
            }),
            "html" | "htm" | "xhtml" => Some(Self::Html),
            "css" => Some(Self::Css),
            "sh" | "bash" | "zsh" | "ksh" => Some(Self::Shell),
            "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdwn" => Some(Self::Markdown),
            "mdx" => Some(Self::Mdx),
            "yaml" | "yml" => Some(Self::Yaml),
            "toml" => Some(Self::Toml),
            "log" => Some(Self::Log),
            "rst" | "rest" => Some(Self::Rst),
            "tex" | "ltx" | "latex" | "sty" | "cls" | "dtx" | "bbl" => Some(Self::Latex),
            "org" => Some(Self::Org),
            "man" | "mdoc" | "roff" | "nroff" | "groff" | "tr" => Some(Self::Roff),
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" if roff::is_man_page(head) => {
                Some(Self::Roff)
            }
            "adoc" | "asciidoc" | "asc" if !head.starts_with(b"-----BEGIN PGP") => {
                Some(Self::AsciiDoc)
            }
            "xml" | "xsd" | "xsl" | "xslt" | "svg" | "plist" | "dbk" | "docbook" | "dita"
            | "ditamap" | "rss" | "atom" | "xlf" | "xliff" | "csproj" | "vbproj" | "fsproj"
            | "vcxproj" | "props" | "targets" | "resx" | "nuspec" | "wsdl" | "kml" | "gpx" => {
                Some(Self::Xml)
            }
            _ => {
                let name = path.file_name().and_then(OsStr::to_str);
                Self::of_shell_settings(name.unwrap_or_default())
                    .or_else(|| Self::of_script(head))
                    .or_else(|| head.starts_with(b"<?xml ").then_some(Self::Xml))
            }
        }
    }

    fn of_shell_settings(name: &str) -> Option<Self> {
        let name = name.trim_start_matches('.');
        let names = ["bashrc", "bash_profile", "bash_aliases", "profile"];
        let zsh = ["zshrc", "zshenv", "zprofile", "zlogin"];
        (names.contains(&name) || zsh.contains(&name)).then_some(Self::Shell)
    }

    /// By the program in the `#!` line.
    fn of_script(head: &[u8]) -> Option<Self> {
        let line = head.strip_prefix(b"#!")?.split(|b| *b == b'\n').next()?;
        let mut words = line.split(|b| matches!(b, b' ' | b'/' | b'\r' | b'\t'));
        words.find_map(|word| match word {
            _ if word.starts_with(b"python") => Some(Self::Python),
            b"node" | b"bun" => Some(Self::JavaScript),
            b"deno" | b"ts-node" | b"tsx" => Some(Self::TypeScript),
            b"sh" | b"bash" | b"dash" | b"zsh" | b"ksh" => Some(Self::Shell),
            _ => None,
        })
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Csv { separator: b'\t' } => "TSV",
            Self::Csv { .. } => "CSV",
            Self::Json => "JSON",
            Self::Markdown => "Markdown",
            Self::Mdx => "MDX",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::CSharp => "C#",
            Self::Css => "CSS",
            Self::Html => "HTML",
            Self::Java => "Java",
            Self::JavaScript => "JavaScript",
            Self::Shell => "Shell",
            Self::Sql { .. } => "SQL",
            Self::TypeScript => "TypeScript",
            Self::Xml => "XML",
            Self::Yaml => "YAML",
            Self::Rst => "reStructuredText",
            Self::AsciiDoc => "AsciiDoc",
            Self::Latex => "LaTeX",
            Self::Log => "Log",
            Self::Roff => "roff",
            Self::Org => "Org",
            Self::Python => "Python",
            Self::Toml => "TOML",
        }
    }

    /// How this language comments a line, or `None` if it has no comments (FR-EDIT-9).
    #[must_use]
    pub fn comment_syntax(self) -> Option<CommentSyntax> {
        Some(match self {
            Self::C
            | Self::Cpp
            | Self::CSharp
            | Self::Java
            | Self::JavaScript
            | Self::TypeScript
            | Self::AsciiDoc => CommentSyntax::Line("//"),
            Self::Python | Self::Shell | Self::Toml | Self::Yaml | Self::Org => {
                CommentSyntax::Line("#")
            }
            Self::Sql { .. } => CommentSyntax::Line("--"),
            Self::Latex => CommentSyntax::Line("%"),
            Self::Roff => CommentSyntax::Line(".\\\""),
            Self::Rst => CommentSyntax::Line(".."),
            Self::Css => CommentSyntax::Block("/*", "*/"),
            Self::Html | Self::Xml | Self::Markdown | Self::Mdx => {
                CommentSyntax::Block("<!--", "-->")
            }
            Self::Json | Self::Csv { .. } | Self::Log => return None,
        })
    }

    /// The state at the start of a file.
    #[must_use]
    pub fn start(self) -> State {
        State(match self {
            Self::Csv { .. } => Inner::Csv(csv::State::START),
            Self::Json => Inner::Json(json::State::START),
            Self::Markdown | Self::Mdx => Inner::Markdown(markdown::State::START),
            Self::Yaml => Inner::Yaml(yaml::State::START),
            Self::Rst => Inner::Rst(rst::State::START),
            Self::AsciiDoc => Inner::AsciiDoc(asciidoc::State::START),
            Self::Latex => Inner::Latex(latex::State::START),
            Self::Log => Inner::Log(log::State::START),
            Self::Roff => Inner::Roff(roff::State::START),
            Self::Org => Inner::Org(org::State::START),
            Self::Python => Inner::Python(python::State::START),
            Self::Toml => Inner::Toml(toml::State::START),
            Self::Css => Inner::Css(css::State::START),
            Self::Html | Self::Xml => Inner::Html(html::State::START),
            Self::Shell => Inner::Shell(shell::State::START),
            Self::Sql { .. } => Inner::Sql(sql::State::START),
            Self::C
            | Self::Cpp
            | Self::CSharp
            | Self::Java
            | Self::JavaScript
            | Self::TypeScript => Inner::Code(code::State::START),
        })
    }

    /// For the languages that share a lexer.
    fn rules(self) -> Option<&'static code::Rules> {
        Some(match self {
            Self::C => &code::C,
            Self::Cpp => &code::CPP,
            Self::CSharp => &code::CSHARP,
            Self::Java => &code::JAVA,
            Self::JavaScript => &code::JAVASCRIPT,
            Self::TypeScript => &code::TYPESCRIPT,
            _ => return None,
        })
    }

    /// Whether every line starts in the [`start`](Self::start) state.
    #[must_use]
    pub fn is_line_local(self) -> bool {
        matches!(self, Self::Json | Self::Log)
    }

    /// The state after `bytes`.
    #[must_use]
    pub fn advance(self, state: State, bytes: &[u8]) -> State {
        // Both skip to the last bytes that matter.
        if let (Self::Csv { separator }, Inner::Csv(s)) = (self, state.0) {
            return State(Inner::Csv(csv::advance(separator, s, bytes)));
        }
        if self.is_line_local()
            && let Some(newline) = bytes.iter().rposition(|b| *b == b'\n')
        {
            return self.run(self.start(), &bytes[newline + 1..], &mut Ignore);
        }
        self.run(state, bytes, &mut Ignore)
    }

    /// The tokens in `bytes`, in order and without overlaps. What a token is can depend
    /// on what follows it, so the last one may be wrong if `bytes` ends within it.
    #[must_use]
    pub fn tokens(self, state: State, bytes: &[u8]) -> Vec<Token> {
        let mut tokens = Vec::new();
        self.run(state, bytes, &mut tokens);
        tokens
    }

    fn run(self, state: State, bytes: &[u8], sink: &mut impl Sink) -> State {
        if let (Some(rules), Inner::Code(s)) = (self.rules(), state.0) {
            return State(Inner::Code(code::run(rules, s, bytes, sink)));
        }
        State(match (self, state.0) {
            (Self::Csv { separator }, Inner::Csv(s)) => {
                Inner::Csv(csv::run(separator, s, bytes, sink))
            }
            (Self::Json, Inner::Json(s)) => Inner::Json(json::run(s, bytes, sink)),
            (Self::Yaml, Inner::Yaml(s)) => Inner::Yaml(yaml::run(s, bytes, sink)),
            (Self::Rst, Inner::Rst(s)) => Inner::Rst(rst::run(s, bytes, sink)),
            (Self::AsciiDoc, Inner::AsciiDoc(s)) => Inner::AsciiDoc(asciidoc::run(s, bytes, sink)),
            (Self::Latex, Inner::Latex(s)) => Inner::Latex(latex::run(s, bytes, sink)),
            (Self::Log, Inner::Log(s)) => Inner::Log(log::run(s, bytes, sink)),
            (Self::Roff, Inner::Roff(s)) => Inner::Roff(roff::run(s, bytes, sink)),
            (Self::Org, Inner::Org(s)) => Inner::Org(org::run(s, bytes, sink)),
            (Self::Toml, Inner::Toml(s)) => Inner::Toml(toml::run(s, bytes, sink)),
            (Self::Markdown | Self::Mdx, Inner::Markdown(s)) => {
                Inner::Markdown(markdown::run(self == Self::Mdx, s, bytes, sink))
            }
            (Self::Python, Inner::Python(s)) => Inner::Python(python::run(s, bytes, sink)),
            (Self::Css, Inner::Css(s)) => Inner::Css(css::run(s, bytes, sink)),
            (Self::Html | Self::Xml, Inner::Html(s)) => Inner::Html(html::run(s, bytes, sink)),
            (Self::Shell, Inner::Shell(s)) => Inner::Shell(shell::run(s, bytes, sink)),
            (Self::Sql { backslashes }, Inner::Sql(s)) => {
                Inner::Sql(sql::run(backslashes, s, bytes, sink))
            }
            // The state of another language: start anew rather than panic.
            _ => return self.run(self.start(), bytes, sink),
        })
    }
}

/// C and C++ share the extension `.h`.
fn is_cpp_header(head: &[u8]) -> bool {
    let starts = |line: &[u8]| {
        let line = line.trim_ascii_start();
        let words: [&[u8]; 5] = [b"class ", b"namespace ", b"template", b"using ", b"public:"];
        words.iter().any(|word| line.starts_with(word))
    };
    head.split(|b| *b == b'\n').any(starts)
}

/// Like `position`, but after the first few bytes it compares blocks of bytes at once.
/// The compiler turns that loop into vector instructions, which it does not do for a
/// loop that can end at any byte.
fn find(bytes: &[u8], is_match: impl Fn(u8) -> bool) -> Option<usize> {
    const BLOCK: usize = 32;
    let (near, far) = bytes.split_at(bytes.len().min(BLOCK));
    if let Some(i) = near.iter().position(|b| is_match(*b)) {
        return Some(i);
    }
    let (blocks, _) = far.as_chunks::<BLOCK>();
    let has_match = |block: &[u8; BLOCK]| block.iter().fold(false, |any, b| any | is_match(*b));
    let skipped = blocks.iter().take_while(|b| !has_match(b)).count() * BLOCK;
    let found = far[skipped..].iter().position(|b| is_match(*b));
    found.map(|i| near.len() + skipped + i)
}

/// Receives tokens. Scanning a whole file needs only the state, so it ignores them.
trait Sink {
    const WANTS_TOKENS: bool;
    fn token(&mut self, range: Range<usize>, class: Class);
}

struct Ignore;

impl Sink for Ignore {
    const WANTS_TOKENS: bool = false;
    fn token(&mut self, _: Range<usize>, _: Class) {}
}

impl Sink for Vec<Token> {
    const WANTS_TOKENS: bool = true;
    fn token(&mut self, range: Range<usize>, class: Class) {
        match self.last_mut() {
            _ if range.is_empty() => {}
            Some(last) if last.class == class && last.range.end == range.start => {
                last.range.end = range.end;
            }
            _ => self.push(Token { range, class }),
        }
    }
}

#[cfg(test)]
mod tests;
