use std::path::Path;

use proptest::prelude::*;

use super::*;

mod languages;
mod prose;

const COMMA: Language = Language::Csv { separator: b',' };
const LANGUAGES: [Language; 23] = [
    COMMA,
    Language::Markdown,
    Language::Mdx,
    Language::Xml,
    Language::Yaml,
    Language::Rst,
    Language::AsciiDoc,
    Language::Latex,
    Language::Roff,
    Language::Org,
    Language::Json,
    Language::Python,
    Language::C,
    Language::Cpp,
    Language::CSharp,
    Language::Css,
    Language::Html,
    Language::Java,
    Language::JavaScript,
    Language::Shell,
    Language::Sql { backslashes: false },
    Language::Sql { backslashes: true },
    Language::TypeScript,
];

/// Tokens as `class:text`.
fn lex(language: Language, text: &str) -> Vec<String> {
    let tokens = language.tokens(language.start(), text.as_bytes());
    let describe = |t: &Token| format!("{:?}:{}", t.class, &text[t.range.clone()]);
    tokens.iter().map(describe).collect()
}

/// Like [`lex`], without punctuation.
fn words(language: Language, text: &str) -> Vec<String> {
    let mut tokens = lex(language, text);
    tokens.retain(|t| !t.starts_with("Punctuation"));
    tokens
}

// covers: FR-SYN-1
#[test]
fn csv_columns() {
    assert_eq!(
        lex(COMMA, "id,name\n1,\"a, \"\"b\"\"\nc\",3\n"),
        [
            "Column(0):id",
            "Column(1):name",
            "Column(0):1",
            "Column(1):\"a, \"\"b\"\"\nc\"",
            "Column(2):3"
        ]
    );
    // A quote inside a plain field is text.
    assert_eq!(
        lex(COMMA, "5\" pipe,x\ny"),
        ["Column(0):5\" pipe", "Column(1):x", "Column(0):y"]
    );
    assert_eq!(lex(COMMA, ",,a"), ["Column(2):a"]);
    let wide = lex(COMMA, "0,1,2,3,4,5,6");
    assert_eq!(wide[6], "Column(0):6", "the classes repeat");
}

// covers: FR-SYN-1
#[test]
fn json_tokens() {
    let text = r#"{"a\"b" : "c", "d": [-1.5e+3, true, nullx, null]}"#;
    assert_eq!(
        words(Language::Json, text),
        [
            r#"Key:"a\"b""#,
            r#"String:"c""#,
            r#"Key:"d""#,
            "Number:-1.5e+3",
            "Constant:true",
            "Constant:null"
        ]
    );
    assert_eq!(lex(Language::Json, "{}"), ["Punctuation:{}"]);
    // A string without an end stops at the end of the line.
    assert_eq!(
        words(Language::Json, "\"open\n1 \"open\\\n2"),
        ["String:\"open", "Number:1", "String:\"open\\", "Number:2"]
    );
}

// covers: FR-SYN-1
#[test]
fn python_tokens() {
    let text = "async def print(x): # note \"\n    return len(x) + 0xe-1 + 1e-5 is None\n";
    assert_eq!(
        words(Language::Python, text),
        [
            "Keyword:async",
            "Keyword:def",
            "Definition:print",
            "Comment:# note \"",
            "Keyword:return",
            "Builtin:len",
            "Number:0xe",
            "Number:1",
            "Number:1e-5",
            "Keyword:is",
            "Constant:None"
        ]
    );
    assert_eq!(
        words(Language::Python, "class Ünï(object): iffy = def_"),
        ["Keyword:class", "Definition:Ünï", "Builtin:object"]
    );
}

// covers: FR-SYN-1
#[test]
fn python_strings() {
    let strings = |text: &str| words(Language::Python, text);
    assert_eq!(
        strings(r#"a = '' + "" + 'it\'s' + rb"\"""#),
        [
            "String:''",
            "String:\"\"",
            r"String:'it\'s'",
            r#"String:rb"\"""#
        ]
    );
    let long = "\"\"\"one \" two \"\" \\\"\"\" # no\nthree\"\"\"";
    assert_eq!(
        strings(&format!("{long} 1")),
        [format!("String:{long}"), "Number:1".to_owned()]
    );
    assert_eq!(strings("'''a''''b'"), ["String:'''a''''b'"], "two strings");
    assert_eq!(strings("'open\n1"), ["String:'open", "Number:1"]);
    assert_eq!(
        strings("'go\\\r\non' 1"),
        ["String:'go\\\r\non'", "Number:1"]
    );
    assert_eq!(
        strings("if'a'"),
        ["Keyword:if", "String:'a'"],
        "not a prefix"
    );
}

#[test]
fn word_lists_are_sorted_and_found() {
    words::check(json::WORDS);
    words::check(python::WORDS);
    words::check(shell::WORDS);
    words::check(sql::WORDS);
    words::check(yaml::WORDS);
    words::check(asciidoc::WORDS);
    words::check(latex::WORDS);
    words::check(latex::ENVIRONMENTS);
    words::check(org::WORDS);
    for rules in LANGUAGES.iter().filter_map(|l| l.rules()) {
        words::check(rules.words);
        for word in rules.soft.iter().chain(rules.defining) {
            assert!(rules.words.find(word.as_bytes()).is_some(), "{word}");
        }
    }
}

/// Two of these and the 8-byte line count fit in the 16 MiB index budget.
#[test]
fn states_are_small() {
    assert!(size_of::<State>() <= 8, "{}", size_of::<State>());
}

// covers: FR-SYN-3
#[test]
fn detects_languages() {
    let detect = |name: &str, head: &str| Language::detect(Path::new(name), head.as_bytes());
    let csv = |separator| Some(Language::Csv { separator });
    assert_eq!(detect("a.CSV", "a,b;c,d"), csv(b','));
    assert_eq!(detect("a.csv", "\"a,b,c\";d\n1,2,3,4"), csv(b';'));
    assert_eq!(detect("a.csv", "one column\n"), csv(b','));
    assert_eq!(detect("a.tsv", "a,b"), csv(b'\t'));
    assert_eq!(detect("a.b.jsonl", ""), Some(Language::Json));
    assert_eq!(detect("a.py", ""), Some(Language::Python));
    assert_eq!(
        detect("run", "#!/usr/bin/env python3\n"),
        Some(Language::Python)
    );
    assert_eq!(detect("notes.txt", "{}"), None);
}

/// Text made of the pieces that lexers react to, and of arbitrary bytes.
fn input() -> impl Strategy<Value = Vec<u8>> {
    let piece = prop_oneof![
        8 => prop::sample::select(vec![
            "\"", "'", "\"\"\"", "'''", "\\", "\n", "\r\n", ",", "#", ":", " ", "{", "]",
            "def", "class", "print", "true", "nul", "l", "rb", "f", "1", "0x", "e", "-",
            ".5", "_", "ж", "isinstance", "None",
        ]).prop_map(|s| s.as_bytes().to_vec()),
        8 => prop::sample::select(vec![
            "//", "/", "/*", "*/", "*", "`", "${", "}", "$", "(", ")", "((", "))", "@", "#", ";",
            "<", ">", "<<", "<<-", "<<EOF", "EOF", "\n", "\t", "=", "&", "&amp;", "--", "!", "<!--",
            "-->", "<a b=", "<script>", "</script>", "</scr", "<style ", "</style>", "</", "R\"",
            "x(", ")x\"", "type", "x", "from", "include", "this", "return", "if", "for", "in",
            "select", "NULL", "\"\"", "color:", "1'0", "...", "new", "record",
        ]).prop_map(|s| s.as_bytes().to_vec()),
        8 => prop::sample::select(vec![
            "---", "```", "~~~", "#", "## ", "*", "**", "_", "__", "`", "``", "[", "]", "(", ")",
            "![", "](", "<!--", "-->", "<b>", "<http://a>", "- ", "1. ", "> ", "|", "{", "}",
            "import ", "export ", "\n\n", "=", "==", "....", "----", "////", "//", ":", "::",
            ".. ", ".. code::", "|x|", ":role:`", "``x``", "\\section{", "\\begin{verbatim}",
            "\\end{verbatim}", "$", "$$", "%", "\\", "<![CDATA[", "]]>", "<?xml ?>", "key: ",
            "- a", "|-", ">-", "&a", "*a", "!!str", ".TH", ".SH", ".B", "\\fB", "\\fI",
            "\\fR", "\\(em", "\\\"", "'\\\"", "* ", "#+BEGIN_SRC", "#+end_src", "#+TITLE:",
            "[[", "]]", "/", "=", "~", "+", ":PROPERTIES:", "<2024-01-01>", "[ ]", "[X]",
            "[source]", "NOTE: ", "image::", "{name}", "<<id>>", "    ", "\t", "\r\n",
        ]).prop_map(|s| s.as_bytes().to_vec()),
        1 => prop::collection::vec(any::<u8>(), 1..3),
    ];
    prop::collection::vec(piece, 0..60).prop_map(|pieces| pieces.concat())
}

fn classes(len: usize, tokens: &[Token]) -> Vec<Option<Class>> {
    let mut classes = vec![None; len];
    let mut end = 0;
    for t in tokens {
        assert!(t.range.start >= end && !t.range.is_empty(), "{tokens:?}");
        end = t.range.end;
        classes[t.range.clone()].fill(Some(t.class));
    }
    classes
}

proptest! {
    #![proptest_config(otworz_testkit::proptest_config(256))]
    // covers: FR-SYN-2
    #[test]
    fn resuming_anywhere_gives_the_same_tokens(
        bytes in input(),
        cuts in prop::collection::vec(any::<prop::sample::Index>(), 2),
    ) {
        let mut cuts: Vec<_> = cuts.iter().map(|i| i.index(bytes.len() + 1)).collect();
        cuts.sort_unstable();
        for language in LANGUAGES {
            let all = classes(bytes.len(), &language.tokens(language.start(), &bytes));
            let mut state = language.start();
            let mut from = 0;
            for cut in &cuts {
                state = language.advance(state, &bytes[from..*cut]);
                from = *cut;
                let rest = language.tokens(state, &bytes[from..]);
                prop_assert_eq!(&classes(bytes.len() - from, &rest)[..], &all[from..]);
            }
            let end = language.advance(state, &bytes[from..]);
            prop_assert_eq!(end, language.advance(language.start(), &bytes));
        }
    }

    /// Scanning takes shortcuts that lexing for display does not.
    #[test]
    fn scanning_gives_the_state_of_lexing(bytes in input(), cut in any::<prop::sample::Index>()) {
        let (a, b) = bytes.split_at(cut.index(bytes.len() + 1));
        for language in LANGUAGES {
            let start = language.run(language.start(), a, &mut Ignore);
            let mut tokens = Vec::new();
            prop_assert_eq!(language.advance(start, b), language.run(start, b, &mut tokens));
        }
    }

    #[test]
    fn finding_in_blocks_equals_finding(bytes in prop::collection::vec(0..40_u8, 0..120)) {
        let one = bytes.iter().position(|b| *b == 7);
        prop_assert_eq!(find(&bytes, |b| b == 7), one);
    }

    // covers: FR-SYN-2
    #[test]
    fn line_local_languages_can_start_at_any_line(bytes in input()) {
        for language in LANGUAGES.into_iter().filter(|l| l.is_line_local()) {
            let all = classes(bytes.len(), &language.tokens(language.start(), &bytes));
            for (i, _) in bytes.iter().enumerate().filter(|(_, b)| **b == b'\n') {
                let rest = language.tokens(language.start(), &bytes[i + 1..]);
                prop_assert_eq!(&classes(bytes.len() - i - 1, &rest)[..], &all[i + 1..]);
            }
        }
    }
}

// covers: FR-SYN-1
#[test]
fn toml_and_log_lexers_detect_highlight_and_resume() {
    assert_eq!(
        Language::detect(Path::new("Cargo.toml"), b""),
        Some(Language::Toml)
    );
    assert_eq!(
        Language::detect(Path::new("app.log"), b""),
        Some(Language::Log)
    );

    let toml_src = b"# comment\n[package]\nname = \"otworz\"\nactive = true\nport = 8080\n";
    let tokens = Language::Toml.tokens(Language::Toml.start(), toml_src);
    let has = |class: Class, text: &[u8]| {
        tokens
            .iter()
            .any(|t| t.class == class && &toml_src[t.range.clone()] == text)
    };
    assert!(has(Class::Comment, b"# comment"));
    assert!(has(Class::Heading, b"[package]"));
    assert!(has(Class::Key, b"name"));
    assert!(has(Class::String, b"\"otworz\""));
    assert!(has(Class::Constant, b"true"));
    assert!(has(Class::Number, b"8080"));

    let log_src = b"2026-12-18T16:40:00Z ERROR request=\"/api\" code=500\nINFO ok\n";
    let tokens = Language::Log.tokens(Language::Log.start(), log_src);
    let has_log = |class: Class, text: &[u8]| {
        tokens
            .iter()
            .any(|t| t.class == class && &log_src[t.range.clone()] == text)
    };
    assert!(has_log(Class::Number, b"2026-12-18T16:40:00Z"));
    assert!(has_log(Class::Keyword, b"ERROR"));
    assert!(has_log(Class::Key, b"request"));
    assert!(has_log(Class::String, b"\"/api\""));
    assert!(has_log(Class::Key, b"code"));
    assert!(has_log(Class::Number, b"500"));
    assert!(has_log(Class::Builtin, b"INFO"));
}
