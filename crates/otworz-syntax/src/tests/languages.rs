//! What the lexers make of ordinary code.

use super::*;

#[track_caller]
fn check(language: Language, text: &str, expected: &[&str]) {
    assert_eq!(words(language, text), expected);
}

/// The tokens that are strings or comments, which go wrong most easily.
fn texts(language: Language, text: &str) -> Vec<String> {
    let mut tokens = lex(language, text);
    tokens.retain(|t| t.starts_with("String") || t.starts_with("Comment"));
    tokens
}

// covers: FR-SYN-1
#[test]
fn java() {
    check(
        Language::Java,
        "@Override public class Main { // a\n  int x = 0xFF + 1.5e-3f / y; this.class.new; }",
        &[
            "Builtin:@Override",
            "Keyword:public",
            "Keyword:class",
            "Definition:Main",
            "Comment:// a",
            "Builtin:int",
            "Number:0xFF",
            "Number:1.5e-3f",
            "Constant:this",
        ],
    );
    check(
        Language::CSharp,
        "x is not null or \"a\"; var or = and.not;",
        &[
            "Keyword:is",
            "Keyword:not",
            "Constant:null",
            "Keyword:or",
            "String:\"a\"",
            "Keyword:var",
        ],
    );
    let block = "\"\"\"\n  \"one\" \\\"\"\" two\n  \"\"\"";
    assert_eq!(
        texts(
            Language::Java,
            &format!("a({block}, \"\", '\\'', \"b\\\"\") /* * / */")
        ),
        [
            &format!("String:{block}"),
            "String:\"\"",
            "String:'\\''",
            "String:\"b\\\"\"",
            "Comment:/* * / */"
        ]
    );
    // A record is only a word elsewhere.
    check(
        Language::Java,
        "record Point(int x) {} record = record.next;",
        &["Keyword:record", "Definition:Point", "Builtin:int"],
    );
}

// covers: FR-SYN-1
#[test]
fn c_and_cpp() {
    check(
        Language::C,
        "#include <stdio.h>\n  # define N 'a' // one \\\n two\nstruct point *p = NULL;",
        &[
            "Keyword:#include",
            "String:<stdio.h>",
            "Keyword:#",
            "Keyword:define",
            "String:'a'",
            "Comment:// one \\\n two",
            "Keyword:struct",
            "Definition:point",
            "Constant:NULL",
        ],
    );
    check(
        Language::Cpp,
        "enum class Color { A = 1'000'000 }; void f() override; if (a < b) u8\"x\"",
        &[
            "Keyword:enum",
            "Keyword:class",
            "Definition:Color",
            "Number:1'000'000",
            "Builtin:void",
            "Keyword:override",
            "Keyword:if",
            "String:u8\"x\"",
        ],
    );
    let raw = "R\"x(a)\" )y\" \\ \n)x\"";
    assert_eq!(
        texts(Language::Cpp, &format!("f({raw}, LR\"()\", R\"no\")")),
        [
            &format!("String:{raw}"),
            "String:LR\"()\"",
            "String:R\"no\""
        ]
    );
}

// covers: FR-SYN-1
#[test]
fn csharp() {
    check(
        Language::CSharp,
        "#region It's\npublic int X { get; set; } var v = @class.Y;",
        &[
            "Keyword:#region",
            "String:'s",
            "Keyword:public",
            "Builtin:int",
            "Keyword:get",
            "Keyword:set",
            "Keyword:var",
        ],
    );
    assert_eq!(
        texts(
            Language::CSharp,
            r#"a(@"C:\", $@"a""b\", "", """"one """ two"""", $"x\"{y}")"#
        ),
        [
            r#"String:"C:\""#,
            r#"String:"a""b\""#,
            r#"String:"""#,
            r#"String:""""one """ two"""""#,
            r#"String:"x\"{y}""#
        ]
    );
}

// covers: FR-SYN-1
#[test]
fn javascript() {
    check(
        Language::JavaScript,
        "import x from 'y'; const f = async (a) => a.delete(); class #p { static from() {} }",
        &[
            "Keyword:import",
            "Keyword:from",
            "String:'y'",
            "Keyword:const",
            "Keyword:async",
            "Keyword:class",
            "Keyword:static",
        ],
    );
    // A slash divides after a value, and starts a regular expression elsewhere.
    assert_eq!(
        texts(
            Language::JavaScript,
            "a / b / c; f(/[/'\"]\\//g); return /x/; x[0] / 2 // y\n"
        ),
        ["String:/[/'\"]\\//", "String:/x/", "Comment:// y"]
    );
    let nested = "`a ${ {b: `c ${d} e`}.b + 'f' } \\` g $h`";
    check(
        Language::JavaScript,
        &format!("{nested} 1"),
        &[
            "String:`a ",
            "String:`c ",
            "String: e`",
            "String:'f'",
            "String: \\` g $h`",
            "Number:1",
        ],
    );
    check(
        Language::JavaScript,
        "#!/usr/bin/env node\n[...new Set()]\n#x = 1",
        &[
            "Comment:!/usr/bin/env node",
            "Keyword:new",
            "Builtin:Set",
            "Number:1",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn typescript() {
    check(
        Language::TypeScript,
        "import type { A } from 'a'; enum type {}",
        &[
            "Keyword:import",
            "Keyword:type",
            "Keyword:from",
            "String:'a'",
            "Keyword:enum",
            "Definition:type",
        ],
    );
    check(
        Language::TypeScript,
        "type Id = string; let o = { type: 1 }; interface A<T> { readonly b: T } x.type = y as const",
        &[
            "Keyword:type",
            "Definition:Id",
            "Builtin:string",
            "Keyword:let",
            "Number:1",
            "Keyword:interface",
            "Definition:A",
            "Keyword:readonly",
            "Keyword:as",
            "Keyword:const",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn sql() {
    let standard = Language::Sql { backslashes: false };
    let mysql = Language::Sql { backslashes: true };
    check(
        standard,
        "Select \"a b\", 'it''s', 'C:\\' from t -- x\nwhere n > 1e-5 /* * */ - 2",
        &[
            "Keyword:Select",
            "Key:\"a b\"",
            "String:'it''s'",
            "String:'C:\\'",
            "Keyword:from",
            "Comment:-- x",
            "Keyword:where",
            "Number:1e-5",
            "Comment:/* * */",
            "Number:2",
        ],
    );
    check(
        mysql,
        "INSERT INTO `t` VALUES (1,'it\\'s',NULL); # x",
        &[
            "Keyword:INSERT",
            "Keyword:INTO",
            "Key:`t`",
            "Keyword:VALUES",
            "Number:1",
            "String:'it\\'s'",
            "Constant:NULL",
            "Comment:# x",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn shell() {
    check(
        Language::Shell,
        "#!/bin/sh\nA=1 if [ \"$x\" ]; then echo if ${y#a} $1; fi # no\nfor i in *; do a#b; done",
        &[
            "Comment:#!/bin/sh",
            "Key:A",
            "Keyword:if",
            "Builtin:[",
            "String:\"$x\"",
            "Builtin:]",
            "Keyword:then",
            "Builtin:echo",
            "Key:${y#a}",
            "Key:$1",
            "Keyword:fi",
            "Comment:# no",
            "Keyword:for",
            "Keyword:in",
            "Keyword:do",
            "Keyword:done",
        ],
    );
    // Quotes in a command in a string do not end it.
    let nested = r#""a $(sed 's/"x)/'"'" (b "\")")) $z""#;
    check(
        Language::Shell,
        &format!("x={nested} true"),
        &["Key:x", &format!("String:{nested}"), "Constant:true"],
    );
    check(
        Language::Shell,
        "[[ in ]] ] if",
        &["Keyword:[[", "Keyword:]]", "Builtin:]"],
    );
    let body = "it's $x\n EOF\nEOF2\nEOF";
    check(
        Language::Shell,
        &format!("cat <<'EOF' | sort\n{body}\necho $(cd a) 'b'"),
        &[
            "String:'EOF'",
            &format!("String:{body}"),
            "Builtin:echo",
            "Builtin:cd",
            "String:'b'",
        ],
    );
    check(
        Language::Shell,
        "cat <<-X\r\n\ta\r\n\tX\r\necho $((1<<y)) <<< z\nexit",
        &[
            "String:X",
            "String:\ta\r\n\tX\r",
            "Builtin:echo",
            "Builtin:exit",
        ],
    );
}

// covers: FR-SYN-1
#[test]
fn css() {
    check(
        Language::Css,
        "@media print { .a > b:hover { color: #fff; margin: -1.5em 50% !important } }\n#id, p { }",
        &[
            "Keyword:media",
            "Definition:a",
            "Builtin:b",
            "Keyword:hover",
            "Key:color",
            "Number:fff",
            "Key:margin",
            "Number:1.5em",
            "Number:50%",
            "Keyword:important",
            "Definition:id",
            "Builtin:p",
        ],
    );
    assert_eq!(
        texts(Language::Css, "a::before { content: \"\\\"}\" } /* ' */"),
        ["String:\"\\\"}\"", "Comment:/* ' */"]
    );
}

// covers: FR-SYN-1
#[test]
fn html() {
    check(
        Language::Html,
        "<!DOCTYPE html><!-- <a> - -- --><a href=x/y class='b>' hidden>1 &amp; 2 < 3</a><br/>",
        &[
            "Comment:<!DOCTYPE html><!-- <a> - -- -->",
            "Keyword:a",
            "Key:href",
            "String:x/y",
            "Key:class",
            "String:'b>'",
            "Key:hidden",
            "Constant:&amp;",
            "Keyword:a",
            "Keyword:br",
        ],
    );
    check(
        Language::Html,
        "<script async>if (a </b/) '</s'; return 1</SCRIPT >new<style>p { top: 1px }</style><scripts>if",
        &[
            "Keyword:script",
            "Key:async",
            "Keyword:if",
            "String:/b/",
            "String:'</s'",
            "Keyword:return",
            "Number:1",
            "Keyword:SCRIPT",
            "Keyword:style",
            "Builtin:p",
            "Key:top",
            "Number:1px",
            "Keyword:style",
            "Keyword:scripts",
        ],
    );
}

// covers: FR-SYN-3
#[test]
fn detects_more_languages() {
    let detect = |name: &str, head: &str| {
        let language = Language::detect(Path::new(name), head.as_bytes());
        language.map(Language::name)
    };
    for (name, language) in [
        ("Main.java", "Java"),
        ("a.c", "C"),
        ("a.h", "C"),
        ("a.CPP", "C++"),
        ("a.cs", "C#"),
        ("a.jsx", "JavaScript"),
        ("a.d.ts", "TypeScript"),
        ("a.sql", "SQL"),
        ("a.sh", "Shell"),
        (".bashrc", "Shell"),
        ("a.htm", "HTML"),
        ("a.css", "CSS"),
    ] {
        assert_eq!(detect(name, ""), Some(language), "{name}");
    }
    assert_eq!(detect("a.h", "#pragma once\nnamespace x {"), Some("C++"));
    assert_eq!(detect("film.ts", "G\0"), None);
    assert_eq!(detect("run", "#!/usr/bin/env node\n"), Some("JavaScript"));
    assert_eq!(detect("run", "#!/bin/sh\npython"), Some("Shell"));
    assert_eq!(detect("run", "#!/usr/bin/perl\n"), None);
    let dump = Language::detect(Path::new("a.sql"), b"-- MySQL dump");
    assert_eq!(dump, Some(Language::Sql { backslashes: true }));
}
