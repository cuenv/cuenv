use super::{RETIRED_SECTIONS, needs, note, rules_needs, sync};
use crate::commands::sync::SyncMode;
use crate::commands::sync::providers::rules::generate_ignore_files;
use cuenv_core::DryRun;
use cuenv_core::manifest::{Ignore, IgnoreValue};
use proptest::prelude::*;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

fn read(dir: &Path) -> String {
    fs::read_to_string(dir.join(".gitignore")).expect("gitignore")
}

fn git_rules(patterns: &[&str]) -> Ignore {
    let mut ignore = HashMap::new();
    ignore.insert(
        "git".to_string(),
        IgnoreValue::Patterns(patterns.iter().map(ToString::to_string).collect()),
    );
    ignore
}

fn legacy_blocks() -> String {
    RETIRED_SECTIONS
        .iter()
        .map(|name| {
            format!(
                "# BEGIN {name}\nold-{}/\n# END {name}\n",
                name.replace(' ', "-")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn needs_report_what_providers_noted_for_the_directory_only() {
    let first = tempfile::tempdir().expect("tempdir");
    let second = tempfile::tempdir().expect("tempdir");
    note(first.path(), "scripts", ["scripts.gen.cue".to_string()]);
    note(first.path(), "vcs", ["vendor/lib/".to_string()]);
    note(first.path(), "vcs", ["vendor/other/".to_string()]);

    assert_eq!(
        needs(first.path()).expect("needs"),
        vec!["scripts.gen.cue".to_string(), "vendor/other/".to_string()],
        "a provider's later note replaces its earlier one"
    );
    assert_eq!(needs(second.path()).expect("needs"), Vec::<String>::new());
}

#[test]
fn without_rules_the_needs_share_one_block_and_old_blocks_go() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join(".gitignore"),
        format!("target/\n\n{}\n# mine\n.env\n", legacy_blocks()),
    )
    .expect("write");
    note(dir.path(), "scripts", ["scripts.gen.cue".to_string()]);
    note(dir.path(), "vcs", ["vendor/lib/".to_string()]);

    assert!(sync(dir.path(), &SyncMode::Check).expect("check"));
    assert!(sync(dir.path(), &SyncMode::Write).expect("write"));
    let content = read(dir.path());

    assert!(content.contains("# BEGIN cuenv\nscripts.gen.cue\nvendor/lib/\n# END cuenv"));
    for name in RETIRED_SECTIONS {
        assert!(!content.contains(&format!("# BEGIN {name}")), "{content}");
    }
    assert!(!content.contains("old-"), "{content}");
    assert!(content.contains("target/") && content.contains("# mine") && content.contains(".env"));
    assert!(!sync(dir.path(), &SyncMode::Check).expect("check again"));
}

#[test]
fn the_scripts_entry_stays_once_it_is_in_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join(".gitignore"),
        "target/\n\n# BEGIN cuenv scripts\nscripts.gen.cue\n# END cuenv scripts\n",
    )
    .expect("write");
    note(dir.path(), "vcs", ["vendor/lib/".to_string()]);

    sync(dir.path(), &SyncMode::Write).expect("write");
    assert!(
        read(dir.path()).contains("# BEGIN cuenv\nscripts.gen.cue\nvendor/lib/\n# END cuenv"),
        "{}",
        read(dir.path())
    );
    assert!(!sync(dir.path(), &SyncMode::Check).expect("check"));
}

#[test]
fn rules_always_ignore_the_scripts_file_at_the_module_root_only() {
    let module = tempfile::tempdir().expect("tempdir");
    fs::create_dir(module.path().join("cue.mod")).expect("cue.mod");
    fs::create_dir(module.path().join("sub")).expect("sub");

    assert_eq!(
        rules_needs(module.path()).expect("needs"),
        vec!["scripts.gen.cue".to_string()]
    );
    assert_eq!(
        rules_needs(&module.path().join("sub")).expect("needs"),
        Vec::<String>::new()
    );
}

#[test]
fn a_file_with_nothing_to_add_is_left_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(!sync(dir.path(), &SyncMode::Write).expect("write"));
    assert!(!dir.path().join(".gitignore").exists());

    fs::write(dir.path().join(".gitignore"), "target/\n").expect("write");
    assert!(!sync(dir.path(), &SyncMode::Write).expect("write"));
    assert_eq!(read(dir.path()), "target/\n");
}

#[test]
fn a_block_whose_needs_are_gone_is_removed() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join(".gitignore"),
        "target/\n\n# BEGIN cuenv\nvendor/lib/\n# END cuenv\n",
    )
    .expect("write");
    assert!(sync(dir.path(), &SyncMode::Write).expect("write"));
    assert_eq!(read(dir.path()), "target/\n");
}

#[test]
fn rules_merge_the_needs_without_blocks_and_keep_comments() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join(".gitignore"),
        format!("target/\n\n{}", legacy_blocks()),
    )
    .expect("write");
    note(dir.path(), "scripts", ["scripts.gen.cue".to_string()]);
    let ignore = git_rules(&["# build output", "target/", "", "# wrangler", ".wrangler/"]);

    let dry = generate_ignore_files(dir.path(), &ignore, DryRun::Yes).expect("dry run");
    assert!(
        dry.files
            .iter()
            .any(|file| file.status.to_string() != "Unchanged")
    );
    generate_ignore_files(dir.path(), &ignore, DryRun::No).expect("write");
    let content = read(dir.path());

    assert!(!content.contains("BEGIN"), "{content}");
    assert!(
        content.contains("# build output\ntarget/\n\n# wrangler\n.wrangler/\nscripts.gen.cue\n")
    );
    assert!(!content.contains("old-"), "{content}");
    let again = generate_ignore_files(dir.path(), &ignore, DryRun::Yes).expect("dry run");
    assert!(
        again
            .files
            .iter()
            .all(|file| file.status.to_string() == "Unchanged")
    );
}

#[test]
fn a_need_the_user_already_lists_is_not_repeated() {
    let dir = tempfile::tempdir().expect("tempdir");
    note(dir.path(), "scripts", ["scripts.gen.cue".to_string()]);
    generate_ignore_files(dir.path(), &git_rules(&["scripts.gen.cue"]), DryRun::No).expect("write");
    assert_eq!(read(dir.path()).matches("scripts.gen.cue").count(), 1);
}

fn line() -> impl Strategy<Value = String> {
    "[a-z0-9_./*!-]{1,10}( [a-z0-9]{1,5})?|# [a-z]{1,10}|"
}

fn need() -> impl Strategy<Value = String> {
    "[a-z0-9_.-]{1,10}(/[a-z0-9_.-]{1,6}){0,2}/?"
}

proptest! {
    /// With rules, one write produces a file that holds every need and the
    /// user's own lines in order, has no managed block, and is then in sync.
    #[test]
    fn rules_output_is_complete_blockless_and_stable(
        user in prop::collection::vec(line(), 1..8),
        scripts in prop::collection::vec(need(), 0..3),
        vcs in prop::collection::vec(need(), 0..3),
        stale in any::<bool>(),
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        if stale {
            fs::write(dir.path().join(".gitignore"), legacy_blocks()).expect("write");
        }
        note(dir.path(), "scripts", scripts.clone());
        note(dir.path(), "vcs", vcs.clone());
        let user_refs: Vec<&str> = user.iter().map(String::as_str).collect();
        let ignore = git_rules(&user_refs);

        generate_ignore_files(dir.path(), &ignore, DryRun::No).expect("write");
        let content = read(dir.path());
        let lines: Vec<&str> = content.lines().collect();

        prop_assert!(!lines.iter().any(|line| line.starts_with("# BEGIN ") || line.starts_with("# END ")));
        for want in scripts.iter().chain(vcs.iter()) {
            prop_assert!(lines.contains(&want.as_str()), "{want} missing from {content}");
        }
        let kept: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| user.iter().any(|user_line| user_line == line))
            .collect();
        let mut at = 0;
        for user_line in user.iter().filter(|user_line| !user_line.is_empty()) {
            let found = kept[at..].iter().position(|line| line == user_line);
            prop_assert!(found.is_some(), "{user_line} lost or reordered in {content}");
            at += found.unwrap_or(0) + 1;
        }
        let again = generate_ignore_files(dir.path(), &ignore, DryRun::Yes).expect("dry run");
        prop_assert!(again.files.iter().all(|file| file.status.to_string() == "Unchanged"));
    }

    /// Without rules, the hand-written lines survive, the needs share one
    /// block, no old block remains, and a second run changes nothing.
    #[test]
    fn fallback_block_keeps_the_file_and_is_stable(
        hand in prop::collection::vec(line(), 0..8),
        needed in prop::collection::vec(need(), 1..4),
        stale in any::<bool>(),
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut original = hand.join("\n");
        if stale {
            original.push_str("\n\n");
            original.push_str(&legacy_blocks());
        }
        fs::write(dir.path().join(".gitignore"), format!("{original}\n")).expect("write");
        note(dir.path(), "vcs", needed.clone());

        sync(dir.path(), &SyncMode::Write).expect("write");
        let content = read(dir.path());

        prop_assert_eq!(content.matches("# BEGIN cuenv\n").count(), 1);
        for name in RETIRED_SECTIONS {
            let marker = format!("# BEGIN {name}");
            prop_assert!(!content.contains(&marker));
        }
        for want in &needed {
            prop_assert!(content.lines().any(|line| line == want));
        }
        let before: Vec<&str> = hand.iter().map(String::as_str).filter(|line| !line.is_empty()).collect();
        let after: Vec<&str> = content
            .lines()
            .filter(|line| !line.is_empty())
            .take(before.len())
            .collect();
        prop_assert_eq!(before, after);
        prop_assert!(!sync(dir.path(), &SyncMode::Check).expect("check"));
    }
}
