//! `cargo xtask trace`: lists MVP requirements that no test or benchmark covers
//! (docs/requirements.md §8).
//!
//! Requirements are the rows of the tables in docs/requirements.md whose first cell is
//! an ID such as `FR-SAVE-5`. A row is an MVP requirement if its table has a Priority
//! column that says "MVP", or if its table has no priority column: those requirements
//! hold for every release. Coverage is a `covers: ID, ID` comment anywhere in a `.rs`
//! file of the workspace.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const REQUIREMENTS: &str = "docs/requirements.md";
const SEARCHED: &[&str] = &["crates", "xtask"];

#[derive(Debug, PartialEq, Eq)]
pub struct Requirement {
    pub id: String,
    pub mvp: bool,
}

pub fn run(root: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(root.join(REQUIREMENTS))
        .map_err(|e| format!("cannot read {REQUIREMENTS}: {e}"))?;
    let requirements = requirements(&text);
    let mut covered: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for dir in SEARCHED {
        for file in rust_files(&root.join(dir))? {
            let text = std::fs::read_to_string(&file)
                .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
            let relative = file.strip_prefix(root).unwrap_or(&file).to_owned();
            for id in covers(&text) {
                covered.entry(id).or_default().push(relative.clone());
            }
        }
    }
    let known: BTreeSet<&str> = requirements.iter().map(|r| r.id.as_str()).collect();
    let unknown: Vec<_> = covered
        .iter()
        .filter(|(id, _)| !known.contains(id.as_str()))
        .collect();
    let mvp: Vec<_> = requirements.iter().filter(|r| r.mvp).collect();
    let missing: Vec<_> = mvp
        .iter()
        .filter(|r| !covered.contains_key(&r.id))
        .collect();
    println!(
        "{} of {} MVP requirements are covered",
        mvp.len() - missing.len(),
        mvp.len()
    );
    for requirement in &missing {
        println!("  not covered: {}", requirement.id);
    }
    for (id, files) in &unknown {
        println!("  unknown requirement {id} in {}", files[0].display());
    }
    if missing.is_empty() && unknown.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} MVP requirements not covered, {} unknown IDs",
            missing.len(),
            unknown.len()
        ))
    }
}

/// The requirements in the tables of `markdown`.
pub fn requirements(markdown: &str) -> Vec<Requirement> {
    let mut found = Vec::new();
    // Which column holds the priority in the current table, if any.
    let mut priority: Option<usize> = None;
    for line in markdown.lines() {
        let Some(cells) = cells(line) else {
            priority = None;
            continue;
        };
        if cells.first().is_some_and(|c| *c == "ID") {
            priority = cells.iter().position(|c| *c == "Priority");
            continue;
        }
        let Some(id) = cells.first().filter(|c| is_id(c)) else {
            continue;
        };
        let mvp = match priority {
            Some(column) => cells.get(column).is_some_and(|c| c.contains("MVP")),
            None => true,
        };
        found.push(Requirement {
            id: (*id).to_owned(),
            mvp,
        });
    }
    found
}

/// The cells of a table row, or `None` if the line is not one.
fn cells(line: &str) -> Option<Vec<&str>> {
    let inner = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(str::trim).collect())
}

/// `FR-SAVE-5`, `FR-SAVE-3a`, `NFR-PERF-1a`.
fn is_id(text: &str) -> bool {
    let mut parts = text.split('-');
    let (Some(kind), Some(area), Some(number), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    matches!(kind, "FR" | "NFR")
        && !area.is_empty()
        && area
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && number.starts_with(|c: char| c.is_ascii_digit())
        && number.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The IDs named in `covers:` comments.
pub fn covers(source: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for line in source.lines() {
        let Some((_, list)) = line.split_once("covers:") else {
            continue;
        };
        let words = list.split(|c: char| c == ',' || c.is_whitespace());
        ids.extend(words.filter(|w| is_id(w)).map(str::to_owned));
    }
    ids
}

fn rust_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(dir) = pending.pop() {
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
            let path = entry.path();
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') || name == "target" {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            if kind.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirements_and_their_priority() {
        let markdown = "\
| ID | Requirement | Priority |
|---|---|---|
| FR-OPEN-1 | Opens a path. | MVP |
| FR-OPEN-2 | Drag and drop. | v1 |
| FR-SAVE-6 | Checks. | MVP (focus + save), v1 (watch) |
| FR-SAVE-3a | Later. | v1 |

| ID | Requirement |
|---|---|
| NFR-RES-1 | No blocking. |

| ID | Metric | Target |
|---|---|---|
| NFR-PERF-1a | Hand-off | < 150 ms |
| not a requirement | x | MVP |
";
        let found: Vec<_> = requirements(markdown)
            .into_iter()
            .map(|r| (r.id, r.mvp))
            .collect();
        let expected = [
            ("FR-OPEN-1", true),
            ("FR-OPEN-2", false),
            ("FR-SAVE-6", true),
            ("FR-SAVE-3a", false),
            ("NFR-RES-1", true),
            ("NFR-PERF-1a", true),
        ];
        let expected: Vec<_> = expected
            .iter()
            .map(|(i, m)| ((*i).to_owned(), *m))
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn ids_in_covers_comments() {
        let source = "\
// covers: FR-SAVE-2, FR-SAVE-5, NFR-REL-1
    // covers: FR-SAVE-3a
// FR-OPEN-1 is mentioned, not covered
// covers: nothing-here, FR-, FR-X-y
";
        assert_eq!(
            covers(source),
            ["FR-SAVE-2", "FR-SAVE-5", "NFR-REL-1", "FR-SAVE-3a"]
        );
    }

    #[test]
    fn the_real_documents_can_be_read() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let text = std::fs::read_to_string(root.join(REQUIREMENTS)).unwrap();
        let found = requirements(&text);
        assert!(found.iter().any(|r| r.id == "FR-SAVE-5" && r.mvp));
        assert!(found.iter().any(|r| r.id == "FR-OPEN-2" && !r.mvp));
        assert!(!rust_files(&root.join("xtask")).unwrap().is_empty());
    }

    // covers: NFR-ENG-3
    #[test]
    fn every_adr_is_indexed_in_readme() {
        let adr_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/adr");
        let readme = std::fs::read_to_string(adr_dir.join("README.md")).unwrap();
        let mut count = 0;
        for entry in std::fs::read_dir(&adr_dir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if name.ends_with(".md")
                && name != "README.md"
                && name != "0000-template.md"
                && name.as_bytes().first().is_some_and(u8::is_ascii_digit)
            {
                assert!(
                    readme.contains(&name),
                    "ADR {name} is missing from docs/adr/README.md"
                );
                count += 1;
            }
        }
        assert!(count >= 30, "expected ADRs in docs/adr/, found {count}");
    }
}
