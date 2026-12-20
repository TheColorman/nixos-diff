use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use similar::TextDiff;

const DIRECTORIES: [&str; 2] = ["nixos/doc/manual/release-notes", "doc/release-notes"];

type Notes = BTreeMap<String, String>;

#[derive(Deserialize)]
struct Entry {
    path: String,
    #[serde(rename = "type")]
    kind: String,
}

pub fn fetch(agent: &ureq::Agent, revision: &str) -> Result<Notes> {
    collect(
        |path| {
            let url = format!("https://api.github.com/repos/NixOS/nixpkgs/contents/{path}");
            match agent
                .get(&url)
                .query("ref", revision)
                .header("Accept", "application/vnd.github+json")
                .call()
            {
                Ok(mut response) => {
                    let entries: Vec<Entry> = response
                        .body_mut()
                        .read_json()
                        .with_context(|| format!("could not read directory {path}"))?;
                    // The Contents API returns at most 1,000 entries. Never silently
                    // compare incomplete snapshots if a directory reaches that limit.
                    ensure!(
                        entries.len() < 1000,
                        "directory {path} reaches GitHub's 1,000-entry listing limit"
                    );
                    Ok(Some(entries))
                }
                Err(ureq::Error::StatusCode(404)) => Ok(None),
                Err(error) => Err(error).with_context(|| format!("could not list {path}")),
            }
        },
        |path| {
            let url = format!("https://raw.githubusercontent.com/NixOS/nixpkgs/{revision}/{path}");
            agent
                .get(&url)
                .call()
                .with_context(|| format!("could not fetch {path}"))?
                .body_mut()
                .read_to_string()
                .with_context(|| format!("could not read {path}"))
        },
    )
    .with_context(|| format!("could not fetch release-note directories at nixpkgs {revision}"))
}

fn collect(
    list: impl Fn(&str) -> Result<Option<Vec<Entry>>>,
    read: impl Fn(&str) -> Result<String>,
) -> Result<Notes> {
    let mut notes = Notes::new();
    let mut pending = Vec::new();
    let mut found = false;
    for directory in DIRECTORIES {
        if let Some(entries) = list(directory)? {
            found = true;
            pending.extend(entries);
        }
    }
    ensure!(found, "no release-note directories found");
    while let Some(entry) = pending.pop() {
        match entry.kind.as_str() {
            "dir" => {
                pending.extend(
                    list(&entry.path)?
                        .with_context(|| format!("listed directory {} is missing", entry.path))?,
                );
            }
            "file" => {
                notes.insert(entry.path.clone(), read(&entry.path)?);
            }
            kind => bail!(
                "unsupported release-note entry type {kind:?} at {}",
                entry.path
            ),
        }
    }
    Ok(notes)
}

pub fn write(out: &mut impl Write, old: &Notes, new: &Notes, render: bool) -> Result<()> {
    let paths: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    for path in paths {
        let old_notes = old.get(path);
        let new_notes = new.get(path);
        if old_notes == new_notes {
            continue;
        }
        let old_text = old_notes.map(String::as_str).unwrap_or_default();
        let new_text = new_notes.map(String::as_str).unwrap_or_default();
        if old_text.is_empty() && new_text.is_empty() {
            // Text diffs have no hunks for empty files, but their presence changed.
            if render {
                let action = if old_notes.is_none() {
                    "added"
                } else {
                    "deleted"
                };
                write_terminal_text(out, &format!("\n{path} ({action} empty file)\n"))?;
            } else {
                let action = if old_notes.is_none() {
                    "new"
                } else {
                    "deleted"
                };
                writeln!(
                    out,
                    "diff --git a/{path} b/{path}\n{action} file mode 100644"
                )?;
            }
        } else if render && path.ends_with(".md") {
            crate::rendered_diff::write(out, path, old_text, new_text)?;
        } else {
            let old_label =
                old_notes.map_or_else(|| "/dev/null".to_owned(), |_| format!("a/{path}"));
            let new_label =
                new_notes.map_or_else(|| "/dev/null".to_owned(), |_| format!("b/{path}"));
            let diff = TextDiff::from_lines(old_text, new_text);
            let mut unified = diff.unified_diff();
            unified.header(&old_label, &new_label);
            if render {
                write_terminal_text(out, &unified.to_string())?;
            } else {
                unified.to_writer(&mut *out)?;
            }
        }
    }
    Ok(())
}

fn write_terminal_text(out: &mut impl Write, text: &str) -> std::io::Result<()> {
    for ch in text.chars() {
        if ch.is_control() && !matches!(ch, '\n' | '\t') {
            write!(out, "{}", ch.escape_default())?;
        } else {
            write!(out, "{ch}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes(files: &[(&str, &str)]) -> Notes {
        files
            .iter()
            .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
            .collect()
    }

    fn diff(old: &Notes, new: &Notes, render: bool) -> String {
        let mut output = Vec::new();
        write(&mut output, old, new, render).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn includes_changes_to_multiple_releases_and_both_directories() {
        let paths = [
            "nixos/doc/manual/release-notes/rl-2505.section.md",
            "nixos/doc/manual/release-notes/rl-2511.section.md",
            "doc/release-notes/rl-2505.section.md",
            "doc/release-notes/rl-2511.section.md",
        ];
        let old = notes(&paths.map(|path| (path, "old\n")));
        let new = notes(&paths.map(|path| (path, "new\n")));
        for render in [false, true] {
            let output = diff(&old, &new, render);
            for path in paths {
                assert!(output.contains(path));
            }
        }
    }

    #[test]
    fn crossing_versions_keeps_changes_to_the_previous_release() {
        let previous = "nixos/doc/manual/release-notes/rl-2505.section.md";
        let next = "nixos/doc/manual/release-notes/rl-2511.section.md";
        let old = notes(&[(previous, "previous release\n")]);
        let new = notes(&[
            (previous, "corrected previous release\n"),
            (next, "next release\n"),
        ]);
        for render in [false, true] {
            let output = diff(&old, &new, render);
            assert!(output.contains(previous));
            assert!(output.contains(next));
            assert!(output.contains("corrected previous release"));
            assert!(output.contains("next release"));
        }
    }

    #[test]
    fn raw_diff_labels_additions_and_deletions() {
        let old = notes(&[("deleted.md", "deleted\n"), ("unchanged.md", "same\n")]);
        let new = notes(&[("added.md", "added\n"), ("unchanged.md", "same\n")]);
        assert_eq!(
            diff(&old, &new, false),
            "--- /dev/null\n+++ b/added.md\n@@ -0,0 +1 @@\n+added\n\
             --- a/deleted.md\n+++ /dev/null\n@@ -1 +0,0 @@\n-deleted\n"
        );
    }

    #[test]
    fn rendered_diff_includes_added_and_deleted_documents() {
        let output = diff(
            &notes(&[("deleted.md", "deleted\n")]),
            &notes(&[("added.md", "added\n")]),
            true,
        );
        for text in ["deleted.md", "deleted", "added.md", "added"] {
            assert!(output.contains(text));
        }
    }

    #[test]
    fn empty_file_additions_and_deletions_are_visible() {
        let old = notes(&[("deleted.md", "")]);
        let new = notes(&[("added.md", "")]);
        assert_eq!(
            diff(&old, &new, false),
            "diff --git a/added.md b/added.md\nnew file mode 100644\n\
             diff --git a/deleted.md b/deleted.md\ndeleted file mode 100644\n"
        );
        let rendered = diff(&old, &new, true);
        assert!(rendered.contains("added.md (added empty file)"));
        assert!(rendered.contains("deleted.md (deleted empty file)"));
    }

    #[test]
    fn non_markdown_files_use_raw_diffs_even_in_terminal_mode() {
        let old = notes(&[("release.xml", "<!-- old -->\n")]);
        let new = notes(&[("release.xml", "<!-- new -->\n")]);
        let output = diff(&old, &new, true);
        assert_eq!(output, diff(&old, &new, false));
        assert!(output.contains("-<!-- old -->"));
        assert!(output.contains("+<!-- new -->"));
    }

    #[test]
    fn terminal_fallback_escapes_controls_without_changing_raw_output() {
        let old = Notes::new();
        let new = notes(&[("release.txt", "\x1b[2Jnew\ttext\n")]);
        let rendered = diff(&old, &new, true);
        assert!(!rendered.contains('\x1b'));
        assert!(rendered.contains("\\u{1b}[2Jnew\ttext\n"));
        assert!(diff(&old, &new, false).contains("\x1b[2Jnew\ttext\n"));
    }

    #[test]
    fn identical_snapshots_have_no_output() {
        let snapshot = notes(&[("release.md", "same\n")]);
        for render in [false, true] {
            assert!(diff(&snapshot, &snapshot, render).is_empty());
        }
    }

    #[test]
    fn collects_nested_files_and_all_file_extensions_with_a_missing_root() {
        let snapshot = collect(
            |path| {
                Ok(match path {
                    "doc/release-notes" => Some(vec![
                        Entry {
                            path: "doc/release-notes/release.md".to_owned(),
                            kind: "file".to_owned(),
                        },
                        Entry {
                            path: "doc/release-notes/fragments".to_owned(),
                            kind: "dir".to_owned(),
                        },
                    ]),
                    "doc/release-notes/fragments" => Some(vec![Entry {
                        path: "doc/release-notes/fragments/change.txt".to_owned(),
                        kind: "file".to_owned(),
                    }]),
                    _ => None,
                })
            },
            |path| Ok(format!("contents of {path}")),
        )
        .unwrap();
        assert_eq!(snapshot.len(), 2);
        for path in [
            "doc/release-notes/release.md",
            "doc/release-notes/fragments/change.txt",
        ] {
            assert_eq!(snapshot[path], format!("contents of {path}"));
        }
    }

    #[test]
    fn empty_directory_is_valid_but_missing_roots_are_not() {
        assert!(
            collect(
                |path| Ok((path == DIRECTORIES[0]).then(Vec::new)),
                |_| unreachable!(),
            )
            .unwrap()
            .is_empty()
        );
        assert!(collect(|_| Ok(None), |_| unreachable!()).is_err());
    }

    #[test]
    fn collects_both_roots() {
        let snapshot = collect(
            |path| {
                Ok(Some(vec![Entry {
                    path: format!("{path}/release.md"),
                    kind: "file".to_owned(),
                }]))
            },
            |_| Ok("notes\n".to_owned()),
        )
        .unwrap();
        assert_eq!(
            snapshot,
            notes(&[
                ("nixos/doc/manual/release-notes/release.md", "notes\n"),
                ("doc/release-notes/release.md", "notes\n"),
            ])
        );
    }

    #[test]
    fn listed_subdirectories_must_exist() {
        assert!(
            collect(
                |path| Ok((path == DIRECTORIES[0]).then(|| vec![Entry {
                    path: format!("{path}/missing"),
                    kind: "dir".to_owned(),
                }])),
                |_| unreachable!(),
            )
            .is_err()
        );
    }

    #[test]
    fn fetch_errors_are_not_treated_as_missing_notes() {
        assert!(collect(|_| bail!("listing failed"), |_| unreachable!()).is_err());
        assert!(
            collect(
                |_| Ok(Some(vec![Entry {
                    path: "release.md".to_owned(),
                    kind: "file".to_owned(),
                }])),
                |_| bail!("fetch failed"),
            )
            .is_err()
        );
    }
}
