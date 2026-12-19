//! What the lexers make of documentation (ADR-0021).

use super::*;

#[track_caller]
fn check(language: Language, text: &str, expected: &[&str]) {
    assert_eq!(lex(language, text), expected, "{text:?}");
}

// covers: FR-SYN-1
#[test]
fn markdown_blocks() {
    let md = Language::Markdown;
    check(
        md,
        "# Title\n## Sub ##\n#tag\n####### seven\n",
        &["Heading:# Title", "Heading:## Sub ##"],
    );
    check(
        md,
        "- one\n* two\n10. ten\n> quote\n---\n***\nText\n===\n",
        &[
            "Punctuation:-",
            "Punctuation:*",
            "Punctuation:10.",
            "Punctuation:>",
            "Punctuation:---",
            "Punctuation:***",
            "Punctuation:===",
        ],
    );
    check(
        md,
        "```rust\nlet a = `b`;\n  ```\nafter `c`\n",
        &[
            "String:```",
            "Keyword:rust",
            "String:let a = `b`;\n  ```\n",
            "String:`c`",
        ],
    );
    check(
        md,
        "~~~~\n~~~\n~~~~~\n**x**",
        &["String:~~~~", "String:~~~\n~~~~~\n", "Strong:**x**"],
    );
    check(
        md,
        "---\ntitle: A\n---\n# B",
        &[
            "Punctuation:---\n",
            "Comment:title: A\n---\n",
            "Heading:# B",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn markdown_inline() {
    let md = Language::Markdown;
    check(
        md,
        "a *em* b **strong** _u_ snake_case_name 2 * 3 * 4 *open\n",
        &["Emphasis:*em*", "Strong:**strong**", "Emphasis:_u_"],
    );
    check(
        md,
        "``a ` b`` \\*not* [text](http://a.b) [ref][r] ![img](i.png) [plain]",
        &[
            "String:``a ` b``",
            "Link:[text]",
            "Punctuation:(http://a.b)",
            "Link:[ref]",
            "Punctuation:[r]",
            "Link:[img]",
            "Punctuation:(i.png)",
        ],
    );
    check(
        md,
        "[r]: https://x.y\n<b>bold</b> <https://a.b> <!-- a\nb --> | x |",
        &[
            "Link:[r]",
            "Punctuation:: https://x.y",
            "Keyword:<b>",
            "Keyword:</b>",
            "Link:<https://a.b>",
            "Comment:<!-- a\nb -->",
            "Punctuation:|",
            "Punctuation:|",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn mdx() {
    check(
        Language::Mdx,
        "import X from 'x'\nexport const a = {\n  b: 1,\n}\n\n# T {1 + {2}}\n",
        &[
            "Keyword:import",
            "Keyword:from",
            "String:'x'",
            "Keyword:export",
            "Keyword:const",
            "Punctuation:=",
            "Punctuation:{",
            "Punctuation::",
            "Number:1",
            "Punctuation:,",
            "Punctuation:}",
            "Heading:# T {1 + {2}}",
        ],
    );
    check(Language::Mdx, "a {b} important", &["Constant:{b}"]);
    check(Language::Markdown, "a {b}", &[]);
}

// covers: FR-SYN-3
#[test]
fn detects_documentation() {
    let detect = |name: &str, head: &str| Language::detect(Path::new(name), head.as_bytes());
    assert_eq!(detect("README.md", ""), Some(Language::Markdown));
    assert_eq!(detect("page.mdx", ""), Some(Language::Mdx));
    assert_eq!(detect("index.rst", ""), Some(Language::Rst));
    assert_eq!(detect("guide.adoc", ""), Some(Language::AsciiDoc));
    assert_eq!(
        detect("key.asc", "-----BEGIN PGP PUBLIC KEY BLOCK-----"),
        None
    );
    assert_eq!(detect("paper.tex", ""), Some(Language::Latex));
    assert_eq!(detect("pom.xml", ""), Some(Language::Xml));
    assert_eq!(
        detect("data", "<?xml version=\"1.0\"?>"),
        Some(Language::Xml)
    );
    assert_eq!(detect("mkdocs.yml", ""), Some(Language::Yaml));
    assert_eq!(detect("notes.org", ""), Some(Language::Org));
    assert_eq!(detect("ls.1", ".TH LS 1\n"), Some(Language::Roff));
    assert_eq!(detect("ls.1", ".\\\" comment\n"), Some(Language::Roff));
    assert_eq!(detect("app.log.1", "2024-01-01 started\n"), None);
}

// covers: FR-SYN-1
#[test]
fn xml() {
    check(
        Language::Xml,
        "<?xml version=\"1.0\"?><a b='c'><![CDATA[ x > ] ]] ]]></a>",
        &[
            "Comment:<?xml version=\"1.0\"?>",
            "Punctuation:<",
            "Keyword:a",
            "Key:b",
            "Punctuation:=",
            "String:'c'",
            "Punctuation:>",
            "String:<![CDATA[ x > ] ]] ]]>",
            "Punctuation:</",
            "Keyword:a",
            "Punctuation:>",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn yaml() {
    let y = Language::Yaml;
    check(
        y,
        "%YAML 1.2\n---\nname: Otworz # c\nport: 8080\non: yes\nurl: http://a:b\nempty:\n",
        &[
            "Comment:%YAML 1.2",
            "Punctuation:---",
            "Key:name",
            "Punctuation::",
            "String:Otworz ",
            "Comment:# c",
            "Key:port",
            "Punctuation::",
            "Number:8080",
            "Key:on",
            "Punctuation::",
            "Constant:yes",
            "Key:url",
            "Punctuation::",
            "String:http://a:b",
            "Key:empty",
            "Punctuation::",
        ],
    );
    check(
        y,
        "- a\n- \"k\": 'it''s' \n  -1: -x\n- &a !!str *b\n",
        &[
            "Punctuation:-",
            "String:a",
            "Punctuation:-",
            "Key:\"k\"",
            "Punctuation::",
            "String:'it''s' ",
            "Key:-1",
            "Punctuation::",
            "String:-x",
            "Punctuation:-",
            "Definition:&a",
            "Keyword:!!str",
            "Builtin:*b",
        ],
    );
    check(
        y,
        "a: |  # keep\n  one: 1\n\n  two\nb: {c: [1, d], e: f}\n",
        &[
            "Key:a",
            "Punctuation::",
            "Punctuation:|  ",
            "Comment:# keep",
            "String:one: 1",
            "String:two",
            "Key:b",
            "Punctuation::",
            "Punctuation:{",
            "Key:c",
            "Punctuation::",
            "Punctuation:[",
            "Number:1",
            "Punctuation:,",
            "String:d",
            "Punctuation:],",
            "Key:e",
            "Punctuation::",
            "String:f",
            "Punctuation:}",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn rst() {
    let r = Language::Rst;
    check(
        r,
        "Title\n=====\n\n- item with *em*, **strong**, ``code`` and `ref`_\n:field: value\n",
        &[
            "Heading:=====",
            "Punctuation:-",
            "Emphasis:*em*",
            "Strong:**strong**",
            "String:``code``",
            "Link:`ref`_",
            "Key::field:",
        ],
    );
    check(
        r,
        "See :ref:`a` and |sub|. Example::\n\n    code *x*\n\n  also code\nback\n",
        &[
            "Keyword::ref:",
            "String:`a`",
            "Constant:|sub|",
            "String:code *x*",
            "String:also code",
        ],
    );
    check(
        r,
        ".. code-block:: python\n   :linenos:\n\n   x = 1\n\n.. note::\n   *Text*\n",
        &[
            "Keyword:.. code-block::",
            "String::linenos:",
            "String:x = 1",
            "Keyword:.. note::",
            "Emphasis:*Text*",
        ],
    );
    check(
        r,
        ".. a comment\n   goes on\n.. _target: http://a\n.. [1] Note\n.. |s| image:: a.png\n..\n",
        &[
            "Comment:.. a comment",
            "Comment:goes on",
            "Definition:.. _target: http://a",
            "Definition:.. [1]",
            "Constant:|s|",
            "Keyword: image::",
            "Comment:..",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn asciidoc() {
    let a = Language::AsciiDoc;
    check(
        a,
        "= Title\n:toc: left\n\n== Part\n// note\n.Example\n[source,rust]\n----\nlet *a* = 1;\n----\n",
        &[
            "Heading:= Title",
            "Key::toc:",
            "Heading:== Part",
            "Comment:// note",
            "Definition:.Example",
            "Keyword:[source,rust]",
            "String:----",
            "String:let *a* = 1;\n----\n",
        ],
    );
    check(
        a,
        "NOTE: Read *this*, _that_ and `code`, not snake_case. See {name} and <<id,here>>.\n",
        &[
            "Keyword:NOTE:",
            "Strong:*this*",
            "Emphasis:_that_",
            "String:`code`",
            "Constant:{name}",
            "Link:<<id,here>>",
        ],
    );
    check(
        a,
        "* one\n. two\nimage::a.png[]\n////\nhidden\n////\n====\n  literal\n| a | b\n",
        &[
            "Punctuation:*",
            "Punctuation:.",
            "Keyword:image::",
            "Comment:////",
            "Comment:hidden\n////\n",
            "Punctuation:====",
            "String:  literal",
            "Punctuation:|",
            "Punctuation:|",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn latex() {
    let l = Language::Latex;
    check(
        l,
        "\\section*[s]{Intro to \\LaTeX{}} % note\n\\emph{a} \\textbf{b} 100\\% $x^2 \\$$ \\[ y \\]",
        &[
            "Keyword:\\section",
            "Punctuation:{",
            "Heading:Intro to \\LaTeX{}",
            "Punctuation:}",
            "Comment:% note",
            "Keyword:\\emph",
            "Punctuation:{",
            "Emphasis:a",
            "Punctuation:}",
            "Keyword:\\textbf",
            "Punctuation:{",
            "Strong:b",
            "Punctuation:}",
            "Keyword:\\%",
            "Constant:$x^2 \\$$",
            "Constant:\\[ y \\]",
        ],
    );
    check(
        l,
        "\\begin{verbatim}\n\\end{x} $ % \\end{verbatim}\n\\verb|a{b| \\url{http://a} $$a$b$$",
        &[
            "Keyword:\\begin",
            "Punctuation:{",
            "Definition:verbatim",
            "Punctuation:}",
            "String:\n\\end{x} $ % ",
            "Keyword:\\end",
            "Punctuation:{",
            "Definition:verbatim",
            "Punctuation:}",
            "Keyword:\\verb",
            "String:|a{b|",
            "Keyword:\\url",
            "Punctuation:{",
            "Link:http://a",
            "Punctuation:}",
            "Constant:$$a$b$$",
        ],
    );
    check(
        l,
        "\\begin{itemize} \\item a & b \\end{itemize}",
        &[
            "Keyword:\\begin",
            "Punctuation:{",
            "Definition:itemize",
            "Punctuation:}",
            "Keyword:\\item",
            "Punctuation:&",
            "Keyword:\\end",
            "Punctuation:{",
            "Definition:itemize",
            "Punctuation:}",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn roff() {
    let r = Language::Roff;
    check(
        r,
        ".\\\" comment\n.TH LS 1\n.SH NAME\nls \\- list \\fBbold\\fR and \\fIit\\fP \\(em \\*(lq x \\[u2014]\n.B \\-l\n",
        &[
            "Comment:.\\\" comment",
            "Keyword:.TH",
            "Definition: LS 1",
            "Keyword:.SH",
            "Heading: NAME",
            "Constant:\\-",
            "Punctuation:\\fB",
            "Strong:bold",
            "Punctuation:\\fR",
            "Punctuation:\\fI",
            "Emphasis:it",
            "Punctuation:\\fP",
            "Constant:\\(em",
            "Constant:\\*(lq",
            "Constant:\\[u2014]",
            "Keyword:.B",
            "Strong: ",
            "Constant:\\-",
            "Strong:l",
        ],
    );
    check(
        r,
        ".Sh DESCRIPTION\nText \\f(BIx\\f[R] \\\" note\n'br\n",
        &[
            "Keyword:.Sh",
            "Heading: DESCRIPTION",
            "Punctuation:\\f(BI",
            "Strong:x",
            "Punctuation:\\f[R]",
            "Comment:\\\" note",
            "Keyword:'br",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn org() {
    let o = Language::Org;
    check(
        o,
        "#+TITLE: Notes\n* TODO Head\n** Sub\n# comment\nSome *bold*, /it/, =verb=, ~code~ and a/b/c.\n",
        &[
            "Keyword:#+TITLE:",
            "Heading: Notes",
            "Heading:* TODO Head",
            "Heading:** Sub",
            "Comment:# comment",
            "Strong:*bold*",
            "Emphasis:/it/",
            "String:=verb=",
            "String:~code~",
        ],
    );
    check(
        o,
        "  #+begin_src rust\n  let a = *b*;\n  #+END_SRC\n- [X] done [[https://a][link]] <2024-01-02 Tue>\n:PROPERTIES:\n:ID: 1\n:END:\n: fixed\n| a | b |\n-----\n",
        &[
            "Keyword:#+begin_src",
            "String:let a = *b*;",
            "Keyword:#+END_SRC",
            "Punctuation:-",
            "Keyword:[X]",
            "Link:[[https://a][link]]",
            "Number:<2024-01-02 Tue>",
            "Key::PROPERTIES:",
            "Key::ID:",
            "Key::END:",
            "String:: fixed",
            "Punctuation:|",
            "Punctuation:|",
            "Punctuation:|",
            "Punctuation:-----",
        ],
    );
    check(
        o,
        "#+BEGIN_COMMENT\nhidden\n#+END_COMMENT\n",
        &[
            "Keyword:#+BEGIN_COMMENT",
            "Comment:hidden",
            "Keyword:#+END_COMMENT",
        ],
    );
}
