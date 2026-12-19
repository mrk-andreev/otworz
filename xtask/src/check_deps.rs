//! Enforces the crate dependency rules from docs/architecture.md §3.2.
//!
//! Uses `cargo tree` output so that xtask stays dependency-free.

use std::process::Command;

/// Workspace crates checked by the rules, excluding xtask itself.
const WORKSPACE_CRATES: &[&str] = &[
    "otworz-storage",
    "otworz-text",
    "otworz-search",
    "otworz-syntax",
    "otworz-editor",
    "otworz-app",
    "otworz-testkit",
];

/// The only crate allowed to depend on GPUI (ADR-0003).
const GPUI_HOST: &str = "otworz-app";

/// Async runtimes are banned everywhere (ADR-0008).
const BANNED_RUNTIMES: &[&str] = &["tokio", "async-std", "smol"];

/// Crates that talk to the network: HTTP clients and servers, TLS, WebSockets. None may
/// be in what Otworz ships (NFR-SEC-1, CLAUDE.md rule 8). GPUI's `gpui_http_client` is
/// allowed: it is only the trait, and without a client set nothing can use it.
const BANNED_NETWORK: &[&str] = &[
    "reqwest",
    "ureq",
    "hyper",
    "isahc",
    "curl",
    "attohttpc",
    "rustls",
    "openssl",
    "native-tls",
    "tungstenite",
    "async-tungstenite",
    "quinn",
];

/// Core crates may only have these direct normal dependencies. Adding one needs an
/// ADR (CLAUDE.md rule 7).
const CORE_ALLOW_LIST: &[(&str, &[&str])] = &[
    ("otworz-storage", &["rustix", "windows-sys", "thiserror"]),
    (
        "otworz-text",
        &["otworz-storage", "memchr", "smallvec", "thiserror"],
    ),
    (
        "otworz-search",
        &["otworz-text", "memchr", "regex-automata"],
    ),
];

pub fn run() -> Result<(), String> {
    let mut violations = Vec::new();
    for &krate in WORKSPACE_CRATES {
        let all = transitive_normal_deps(krate)?;
        violations.extend(check_transitive(krate, &all));
    }
    for &(krate, allowed) in CORE_ALLOW_LIST {
        let direct = direct_normal_deps(krate)?;
        violations.extend(check_allow_list(krate, &direct, allowed));
    }
    let manifest = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../crates/otworz-app/Cargo.toml"
    );
    let manifest =
        std::fs::read_to_string(manifest).map_err(|e| format!("cannot read {manifest}: {e}"))?;
    if !draws_text(&manifest) {
        violations.push(format!(
            "{GPUI_HOST} needs gpui_platform's font-kit feature; without it macOS draws no text"
        ));
    }
    if violations.is_empty() {
        println!("check-deps: {} crates OK", WORKSPACE_CRATES.len());
        Ok(())
    } else {
        Err(format!(
            "dependency rules violated:\n  - {}",
            violations.join("\n  - ")
        ))
    }
}

/// Rules over the full normal + build dependency graph of one crate.
fn check_transitive(krate: &str, deps: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let has = |name: &str| deps.iter().any(|d| d == name);
    if krate != GPUI_HOST && has("gpui") {
        out.push(format!(
            "{krate} depends on gpui; only {GPUI_HOST} may (ADR-0003)"
        ));
    }
    // GPUI's Linux backend uses smol internally, so the GPUI host is exempt here;
    // cargo-deny's `wrappers` rule still bans direct use (deny.toml).
    for runtime in BANNED_RUNTIMES.iter().filter(|_| krate != GPUI_HOST) {
        if has(runtime) {
            out.push(format!(
                "{krate} depends on async runtime {runtime} (ADR-0008)"
            ));
        }
    }
    for network in BANNED_NETWORK {
        if has(network) {
            out.push(format!(
                "{krate} depends on {network}, which talks to the network (NFR-SEC-1)"
            ));
        }
    }
    if krate != "otworz-testkit" && has("otworz-testkit") {
        out.push(format!(
            "{krate} has otworz-testkit as a normal dependency; use [dev-dependencies]"
        ));
    }
    out
}

/// Whether the app's normal dependency on `gpui_platform` enables `font-kit`. Without it
/// GPUI on macOS builds and runs but draws no text at all (spike S12). This reads the
/// manifest because `cargo tree` also counts features enabled only for tests.
fn draws_text(app_manifest: &str) -> bool {
    app_manifest
        .lines()
        .skip_while(|l| l.trim() != "[dependencies]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .any(|l| l.starts_with("gpui_platform ") && l.contains("\"font-kit\""))
}

fn check_allow_list(krate: &str, direct: &[String], allowed: &[&str]) -> Vec<String> {
    direct
        .iter()
        .filter(|d| !allowed.contains(&d.as_str()))
        .map(|d| format!("{krate} has direct dependency {d} outside its allow-list (needs an ADR)"))
        .collect()
}

fn transitive_normal_deps(krate: &str) -> Result<Vec<String>, String> {
    let out = cargo_tree(krate, &["--edges", "normal,build"])?;
    Ok(parse_tree(&out, krate))
}

fn direct_normal_deps(krate: &str) -> Result<Vec<String>, String> {
    let out = cargo_tree(krate, &["--edges", "normal", "--depth", "1"])?;
    Ok(parse_tree(&out, krate))
}

fn cargo_tree(krate: &str, extra: &[&str]) -> Result<String, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(cargo)
        .args(["tree", "--quiet", "--package", krate, "--prefix", "none"])
        .args(["--format", "{p}", "--target", "all"])
        .args(extra)
        .output()
        .map_err(|e| format!("failed to run cargo tree: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo tree -p {krate} failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    String::from_utf8(output.stdout).map_err(|e| format!("cargo tree output is not UTF-8: {e}"))
}

/// Parses `cargo tree --prefix none --format {p}` output into crate names, excluding
/// the root crate. Lines look like `memchr v2.7.4` or `otworz-text v0.0.0 (/path) (*)`.
fn parse_tree(output: &str, root: &str) -> Vec<String> {
    let mut names: Vec<String> = output
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| *name != root)
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_cargo_tree_lines() {
        let out = "otworz-text v0.0.0 (/w/crates/otworz-text)\n\
                   otworz-storage v0.0.0 (/w/crates/otworz-storage)\n\
                   memchr v2.7.4\n\
                   memchr v2.7.4 (*)\n";
        assert_eq!(
            parse_tree(out, "otworz-text"),
            names(&["memchr", "otworz-storage"])
        );
    }

    // covers: NFR-ENG-1
    #[test]
    fn gpui_outside_app_is_rejected() {
        let v = check_transitive("otworz-text", &names(&["gpui", "memchr"]));
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("gpui"));
        assert!(check_transitive("otworz-app", &names(&["gpui"])).is_empty());
    }

    // covers: NFR-ENG-1
    #[test]
    fn async_runtimes_are_rejected_outside_the_gpui_host() {
        assert_eq!(
            check_transitive("otworz-editor", &names(&["tokio"])).len(),
            1
        );
        // GPUI's Linux backend brings smol; cargo-deny `wrappers` guards direct use.
        assert!(check_transitive("otworz-app", &names(&["smol"])).is_empty());
    }

    // covers: NFR-SEC-1
    #[test]
    fn network_crates_are_rejected_everywhere() {
        for krate in ["otworz-app", "otworz-storage"] {
            for network in ["reqwest", "rustls", "hyper"] {
                let v = check_transitive(krate, &names(&[network, "memchr"]));
                assert_eq!(v.len(), 1, "{krate} with {network}");
                assert!(v[0].contains("NFR-SEC-1"), "{}", v[0]);
            }
        }
        // Only the trait, which GPUI always brings.
        assert!(check_transitive("otworz-app", &names(&["gpui_http_client"])).is_empty());
    }

    #[test]
    fn testkit_only_as_dev_dependency() {
        assert_eq!(
            check_transitive("otworz-editor", &names(&["otworz-testkit"])).len(),
            1
        );
    }

    #[test]
    fn allow_list_flags_unknown_direct_deps() {
        let v = check_allow_list("otworz-text", &names(&["memchr", "serde"]), &["memchr"]);
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("serde"));
    }

    #[test]
    fn gpui_without_text_rendering_is_rejected() {
        let with =
            "[dependencies]\ngpui_platform = { version = \"1\", features = [\"font-kit\"] }\n";
        let without = with.replace("font-kit", "x11");
        // A dev-dependency does not count: it changes only the tests.
        let only_tests = format!("{without}[dev-dependencies]\n{}", &with[15..]);
        assert!(draws_text(with));
        assert!(!draws_text(&without));
        assert!(!draws_text(&only_tests));
    }

    // covers: NFR-PORT-2
    #[test]
    fn core_crates_reject_gpui_dependency() {
        for core in [
            "otworz-storage",
            "otworz-text",
            "otworz-search",
            "otworz-syntax",
            "otworz-editor",
        ] {
            let v = check_transitive(core, &names(&["gpui"]));
            assert_eq!(v.len(), 1, "{core} must not depend on gpui");
        }
    }

    // covers: NFR-PORT-1
    #[test]
    fn ci_matrix_covers_macos_linux_and_windows() {
        let ci = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../.github/workflows/ci.yml"
        ))
        .unwrap();
        for os in [
            "ubuntu-latest",
            "macos-latest",
            "macos-15-intel",
            "windows-latest",
        ] {
            assert!(ci.contains(os), "CI matrix missing {os}");
        }
    }

    // covers: NFR-ENG-2
    #[test]
    fn cargo_deny_policy_and_ci_job_are_present() {
        let deny =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../deny.toml")).unwrap();
        assert!(deny.contains("[licenses]"));
        assert!(deny.contains("[advisories]"));
        let ci = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../.github/workflows/ci.yml"
        ))
        .unwrap();
        assert!(ci.contains("cargo-deny"));
    }
}
