//! Relocated public-API unit tests for `zenpi::slash_actions` and `zenpi::slash::format`.

mod attachment_identity_tests {
    use std::{fs, path::Path};

    #[cfg(unix)]
    use serde_json::Value;
    #[cfg(unix)]
    use sha2::{Digest, Sha256};
    #[cfg(unix)]
    use zenpi::backend::MAX_ATTACHMENT_BYTES;
    use zenpi::{
        backend::{AttachmentKind, InputAttachment},
        core::Agent,
        slash_actions::{
            attachment_for_path, plain_queue_input, prompt_attachments, prompt_file_references,
        },
    };
    #[cfg(unix)]
    use zenpi::{
        core::TurnInputRequest,
        session::SessionStore,
        slash_actions::{SlashActionError, attach_value_at},
        tools::ToolContext,
    };

    #[test]
    fn plain_queue_text_uses_native_reference_and_unicode_whitespace_boundaries() {
        for text in [
            "",
            "  ",
            "\u{85}\u{a0}",
            "/help",
            "\u{85}/skill:test",
            "\u{a0}!command",
            "@",
            "@\"unfinished",
            "use @file.txt",
            "use\n@file",
            "use\u{85}@file",
            "use\u{a0}@file",
            "\u{4e2d} @file",
            "x\0y",
        ] {
            assert!(plain_queue_input(text).is_err(), "{text:?}");
        }
        for text in [
            "plain text",
            "\u{4e2d}\u{6587}",
            "a@example.invalid",
            "(@file)",
            "inline /skill:test",
            "inline !command",
            "x\u{1c}@literal",
            "\u{1f600}@literal",
        ] {
            assert!(plain_queue_input(text).is_ok(), "{text:?}");
        }
        assert!(plain_queue_input(&"x".repeat(65536)).is_ok());
        assert!(plain_queue_input(&"x".repeat(65537)).is_err());
        assert!(plain_queue_input(&"\u{4e2d}".repeat(21845)).is_ok());
        assert!(plain_queue_input(&"\u{4e2d}".repeat(21846)).is_err());
    }

    #[test]
    fn shared_prompt_reference_parser_preserves_quotes_boundaries_and_utf8_offsets() {
        let text = "\u{4e2d} mail@example.org @\"file name.txt\" @\"a\\\"b.txt\" @plain.txt";
        let references = prompt_file_references(text).unwrap();
        assert_eq!(references.len(), 3);
        assert_eq!(
            references
                .iter()
                .map(|entry| entry.2.as_str())
                .collect::<Vec<_>>(),
            vec!["file name.txt", "a\"b.txt", "plain.txt"]
        );
        for (start, end, _, closed) in references {
            assert!(closed);
            assert!(text.is_char_boundary(start) && text.is_char_boundary(end));
            assert!(text[start..end].starts_with('@'));
        }
        assert!(!prompt_file_references("@\"unfinished").unwrap()[0].3);
        assert_eq!(prompt_file_references("@").unwrap()[0].2, "");
    }

    #[test]
    fn shared_prompt_reference_parser_enforces_exact_count_and_path_caps() {
        assert_eq!(
            prompt_file_references(&"@file ".repeat(8)).unwrap().len(),
            8
        );
        assert!(prompt_file_references(&"@file ".repeat(9)).is_err());
        assert_eq!(
            prompt_file_references(&format!("@{}", "x".repeat(4096))).unwrap()[0]
                .2
                .len(),
            4096
        );
        assert!(prompt_file_references(&format!("@{}", "x".repeat(4097))).is_err());
    }

    #[test]
    fn shared_prompt_attachment_resolution_requires_complete_workspace_references() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("file name.txt"), "content").unwrap();
        let mut agent = Agent::with_echo(
            zenpi::session::SessionStore::open_in_workspace(
                root.path().join("session.jsonl"),
                root.path(),
            )
            .unwrap(),
        );
        agent.set_attachment_workspace(zenpi::tools::ToolContext::new(root.path()).unwrap());
        assert_eq!(
            prompt_attachments(&agent, "read @\"file name.txt\"").unwrap()[0]
                .path
                .as_deref(),
            Some("file name.txt")
        );
        for text in [
            "read @",
            "read @\"unfinished",
            "read @../outside.txt",
            "read @/etc/passwd",
            "read @missing.txt",
        ] {
            assert!(prompt_attachments(&agent, text).is_err(), "{text}");
        }
        assert!(
            prompt_attachments(&agent, "/skill @missing.txt")
                .unwrap()
                .is_empty()
        );
        assert!(
            prompt_attachments(&agent, "mail@example.org")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn normalized_relative_attachment_remains_a_native_path() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir(root.join("nested")).unwrap();
        let expected = Path::new("nested").join("文件 name.txt");
        fs::write(root.join(&expected), b"selected file").unwrap();
        let attachment = attachment_for_path(root, "./nested/./文件 name.txt").unwrap();
        let encoded = serde_json::to_string(&attachment).unwrap();
        let decoded: InputAttachment = serde_json::from_str(&encoded).unwrap();
        let path = decoded.path.as_deref().unwrap();
        assert_eq!(Path::new(path), expected);
        assert_eq!(fs::read(root.join(path)).unwrap(), b"selected file");
        assert_eq!(attachment.kind, AttachmentKind::File);
        assert_eq!(attachment.mime_type, "text/plain");
    }

    #[cfg(unix)]
    #[test]
    fn literal_backslash_attachment_needs_no_directory_counterpart() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let path = r#"only\quoted"name.txt"#;
        fs::write(root.join(path), b"literal only").unwrap();
        let session = SessionStore::open(root.join("session.jsonl")).unwrap();
        let mut agent = Agent::with_echo(session);
        agent.set_attachment_workspace(ToolContext::new(root).unwrap());
        let value = attach_value_at(&mut agent, root, path).unwrap();
        assert_eq!(value["path"], path);
        let encoded = serde_json::to_string(&value).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), value);
        assert_eq!(agent.pending_attachments()[0].path.as_deref(), Some(path));
    }

    #[cfg(unix)]
    #[test]
    fn attachment_symlink_components_remain_denied() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join("nested/file.txt"), b"inside").unwrap();
        fs::write(outside.path().join("file.txt"), b"outside").unwrap();
        symlink(root.join("nested/file.txt"), root.join(r"linked\file.txt")).unwrap();
        symlink(root.join("nested"), root.join("linked-dir")).unwrap();
        symlink(outside.path(), root.join("outside-dir")).unwrap();
        let session = SessionStore::open(root.join("session.jsonl")).unwrap();
        let mut agent = Agent::with_echo(session);
        agent.set_attachment_workspace(ToolContext::new(root).unwrap());
        for denied in [
            r"linked\file.txt",
            "linked-dir/file.txt",
            "outside-dir/file.txt",
        ] {
            assert!(matches!(
                attach_value_at(&mut agent, root, denied),
                Err(SlashActionError::PathDenied(_))
            ));
            assert!(agent.pending_attachments().is_empty());
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_backslash_still_separates_path_components() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join(r"nested\file.txt"), b"windows native path").unwrap();
        let attachment = attachment_for_path(root, r"nested\file.txt").unwrap();
        let path = attachment.path.as_deref().unwrap();
        assert_eq!(Path::new(path), Path::new("nested/file.txt"));
        assert_eq!(fs::read(root.join(path)).unwrap(), b"windows native path");
        assert!(attachment_for_path(root, r"nested\..\file.txt").is_err());
        assert!(attachment_for_path(root, r"C:\outside.txt").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn literal_backslash_and_directory_attachment_keep_distinct_identities() {
        use std::os::unix::fs::MetadataExt;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let literal = r"note\report.txt";
        let nested = "note/report.txt";
        let literal_bytes = b"literal backslash payload\n";
        let nested_bytes = b"directory payload with a different size\n";
        fs::create_dir(root.join("note")).unwrap();
        fs::write(root.join(literal), literal_bytes).unwrap();
        fs::write(root.join(nested), nested_bytes).unwrap();
        assert_ne!(
            fs::metadata(root.join(literal)).unwrap().ino(),
            fs::metadata(root.join(nested)).unwrap().ino()
        );
        for (index, (path, expected)) in [
            (literal, literal_bytes.as_slice()),
            (nested, nested_bytes.as_slice()),
        ]
        .into_iter()
        .enumerate()
        {
            let session = SessionStore::open(root.join(format!("session-{index}.jsonl"))).unwrap();
            let mut agent = Agent::with_echo(session);
            agent.set_attachment_workspace(ToolContext::new(root).unwrap());
            let value = attach_value_at(&mut agent, root, path).unwrap();
            let staged = agent.pending_attachments()[0].clone();
            let (_, staged_bytes) = ToolContext::new(root)
                .unwrap()
                .read_attachment(staged.path.as_deref().unwrap(), MAX_ATTACHMENT_BYTES)
                .unwrap();
            agent
                .submit(TurnInputRequest::new("inspect attachment"))
                .unwrap();
            let metadata = &agent.history()[0].metadata.as_ref().unwrap()["attachments"][0];
            println!(
                "requested={path:?} receipt={value} staged={staged:?} materialized={metadata}"
            );
            assert_eq!(value["path"], path);
            assert_eq!(staged.path.as_deref(), Some(path));
            assert_eq!(staged_bytes, expected);
            assert_eq!(value["size_bytes"], expected.len());
            assert_eq!(value["sha256"], format!("{:x}", Sha256::digest(expected)));
            assert_eq!(metadata["path"], path);
            assert_eq!(metadata["sha256"], value["sha256"]);
            assert_eq!(metadata["size_bytes"], value["size_bytes"]);
            let encoded = serde_json::to_string(&value).unwrap();
            let decoded: Value = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded["path"], path);
            if path == literal {
                assert!(encoded.contains(r"note\\report.txt"));
            }
            let journal = fs::read_to_string(agent.session().path()).unwrap();
            assert!(!journal.contains(std::str::from_utf8(expected).unwrap().trim()));
        }
    }
}

#[cfg(unix)]
mod diff_identity_tests {
    use std::{fs, os::unix::fs::MetadataExt, path::Path, process::Command};

    use zenpi::slash_actions::{MAX_SLASH_DIFF_BYTES, MAX_STATUS_BYTES, diff_value_at};

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(root)
            // Fixture setup must succeed even when the API under test inherits
            // conflicting modes from its independently spawned test process.
            .env_remove("GIT_GLOB_PATHSPECS")
            .env_remove("GIT_ICASE_PATHSPECS")
            .arg("--literal-pathspecs")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn repository() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        git(
            root.path(),
            &["config", "user.name", "diff identity fixture"],
        );
        git(root.path(), &["config", "user.email", "diff@example.test"]);
        git(root.path(), &["commit", "--allow-empty", "-qm", "initial"]);
        root
    }

    fn collision(tracked: bool) {
        let directory = repository();
        let root = directory.path();
        let literal = r"note\report.txt";
        let nested = "note/report.txt";
        fs::create_dir(root.join("note")).unwrap();
        fs::write(root.join(literal), "literal before\n").unwrap();
        fs::write(root.join(nested), "directory before\n").unwrap();
        assert_ne!(
            fs::metadata(root.join(literal)).unwrap().ino(),
            fs::metadata(root.join(nested)).unwrap().ino()
        );
        if tracked {
            git(root, &["add", "--", literal, nested]);
            git(root, &["commit", "-qm", "two different files"]);
        }
        fs::write(root.join(literal), "EXPECTED_LITERAL_CONTENT\n").unwrap();
        fs::write(root.join(nested), "WRONG_DIRECTORY_CONTENT\n").unwrap();
        let parsed = zenpi::slash::parse(r"/diff note\\report.txt")
            .unwrap()
            .unwrap();
        let zenpi::slash::SlashCommand::Diff { path } = parsed else {
            panic!("expected diff")
        };
        assert_eq!(path.as_deref(), Some(literal));
        let result = diff_value_at(root, path.as_deref());
        println!(
            "tracked={tracked} literal_inode={} nested_inode={} result={result:?}",
            fs::metadata(root.join(literal)).unwrap().ino(),
            fs::metadata(root.join(nested)).unwrap().ino()
        );
        let value = result.unwrap();
        let diff = value["diff"].as_str().unwrap();
        assert!(diff.contains("+EXPECTED_LITERAL_CONTENT"), "{diff}");
        assert!(!diff.contains("WRONG_DIRECTORY_CONTENT"), "{diff}");
        assert_eq!(value["path"], literal);
        let other = diff_value_at(root, Some(nested)).unwrap();
        assert!(
            other["diff"]
                .as_str()
                .unwrap()
                .contains("+WRONG_DIRECTORY_CONTENT")
        );
        assert!(
            !other["diff"]
                .as_str()
                .unwrap()
                .contains("EXPECTED_LITERAL_CONTENT")
        );
    }

    #[test]
    fn tracked_backslash_diff_reads_only_selected_file() {
        collision(true);
    }

    #[test]
    fn inherited_git_pathspec_modes_do_not_break_literal_diff() {
        for variable in ["GIT_GLOB_PATHSPECS", "GIT_ICASE_PATHSPECS"] {
            // Set only the child's environment. Never mutate the process-wide
            // environment shared by other concurrently executing Rust tests.
            let output = Command::new(std::env::current_exe().unwrap())
                .env(variable, "1")
                .args([
                    "--exact",
                    "diff_identity_tests::tracked_backslash_diff_reads_only_selected_file",
                    "--nocapture",
                ])
                .output()
                .unwrap();
            println!(
                "{variable}=1 child={}\n{}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.status.success(), "{variable} broke literal diff");
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
    }

    #[test]
    fn untracked_backslash_diff_reads_only_selected_file() {
        collision(false);
    }

    fn literal_pathspec(selected: &str, neighbor: &str) {
        let directory = repository();
        let root = directory.path();
        fs::write(root.join(selected), "selected before\n").unwrap();
        fs::write(root.join(neighbor), "neighbor before\n").unwrap();
        git(root, &["add", "--", selected, neighbor]);
        git(root, &["commit", "-qm", "literal pathspec files"]);
        fs::write(root.join(selected), "EXPECTED_EXACT_PATH\n").unwrap();
        fs::write(root.join(neighbor), "WRONG_GLOB_NEIGHBOR\n").unwrap();
        let result = diff_value_at(root, Some(selected));
        println!("selected={selected:?} result={result:?}");
        let value = result.unwrap();
        let diff = value["diff"].as_str().unwrap();
        assert!(diff.contains("+EXPECTED_EXACT_PATH"), "{diff}");
        assert!(!diff.contains("WRONG_GLOB_NEIGHBOR"), "{diff}");
        assert!(!value["status"].as_str().unwrap().contains(neighbor));
    }

    #[test]
    fn bracket_filename_is_not_a_git_glob() {
        literal_pathspec("selected[ab].txt", "selecteda.txt");
    }

    #[test]
    fn magic_filename_is_not_a_git_pathspec_directive() {
        literal_pathspec(":(glob)*.txt", "neighbor.txt");
    }

    #[test]
    fn unborn_head_preserves_native_paths_before_and_after_worktree_edits() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        git(root, &["init", "-q"]);
        let selected = r"new\file.txt";
        fs::create_dir(root.join("new")).unwrap();
        fs::write(root.join(selected), "EXPECTED_STAGED\n").unwrap();
        fs::write(root.join("new/file.txt"), "WRONG_STAGED_NEIGHBOR\n").unwrap();
        git(root, &["add", "--", selected, "new/file.txt"]);
        let staged = diff_value_at(root, Some(selected)).unwrap();
        assert!(
            staged["diff"]
                .as_str()
                .unwrap()
                .contains("+EXPECTED_STAGED")
        );
        assert!(
            !staged["diff"]
                .as_str()
                .unwrap()
                .contains("WRONG_STAGED_NEIGHBOR")
        );
        fs::write(root.join(selected), "EXPECTED_UNSTAGED\n").unwrap();
        let unstaged = diff_value_at(root, Some(selected)).unwrap();
        assert!(
            unstaged["diff"]
                .as_str()
                .unwrap()
                .contains("+EXPECTED_UNSTAGED")
        );
        assert!(
            !unstaged["diff"]
                .as_str()
                .unwrap()
                .contains("WRONG_STAGED_NEIGHBOR")
        );
    }

    #[test]
    fn deleted_backslash_file_does_not_select_existing_neighbor() {
        let directory = repository();
        let root = directory.path();
        let selected = r"deleted\file.txt";
        fs::create_dir(root.join("deleted")).unwrap();
        fs::write(root.join(selected), "EXPECTED_DELETED\n").unwrap();
        fs::write(root.join("deleted/file.txt"), "neighbor before\n").unwrap();
        git(root, &["add", "--", selected, "deleted/file.txt"]);
        git(root, &["commit", "-qm", "before deletion"]);
        fs::remove_file(root.join(selected)).unwrap();
        fs::write(root.join("deleted/file.txt"), "WRONG_EXISTING_NEIGHBOR\n").unwrap();
        let value = diff_value_at(root, Some(selected)).unwrap();
        assert!(
            value["diff"]
                .as_str()
                .unwrap()
                .contains("-EXPECTED_DELETED")
        );
        assert!(
            !value["diff"]
                .as_str()
                .unwrap()
                .contains("WRONG_EXISTING_NEIGHBOR")
        );
    }

    #[test]
    fn leading_option_filename_is_a_file_in_both_git_modes() {
        let directory = repository();
        let root = directory.path();
        let selected = "--output=not-an-option.txt";
        fs::write(root.join(selected), "EXPECTED_OPTION_FILENAME\n").unwrap();
        let value = diff_value_at(root, Some(selected)).unwrap();
        assert!(
            value["diff"]
                .as_str()
                .unwrap()
                .contains("+EXPECTED_OPTION_FILENAME")
        );
        git(root, &["add", "--", selected]);
        git(root, &["commit", "-qm", "option-looking filename"]);
        fs::write(root.join(selected), "EXPECTED_TRACKED_OPTION\n").unwrap();
        let value = diff_value_at(root, Some(selected)).unwrap();
        assert!(
            value["diff"]
                .as_str()
                .unwrap()
                .contains("+EXPECTED_TRACKED_OPTION")
        );
        assert!(!root.join("not-an-option.txt").exists());
    }

    #[test]
    fn entirely_new_directories_have_bounded_literal_file_diffs() {
        let directory = repository();
        let root = directory.path();
        fs::write(root.join("seed"), "tracked seed\n").unwrap();
        git(root, &["add", "seed"]);
        git(root, &["commit", "-qm", "repository seed"]);
        let names = [
            r"new[ab]/deep\folder/中文 file",
            "new[ab]/deep/folder/中文 file",
            "new[ab]/deep/quote\" dir/:(glob)*",
        ];
        for (index, name) in names.iter().enumerate() {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("NEW_DIRECTORY_FILE_{index}\n")).unwrap();
        }
        fs::create_dir(root.join("newa")).unwrap();
        fs::write(root.join("newa/neighbor"), "OUTSIDE_NEW_DIRECTORY\n").unwrap();
        assert_ne!(
            fs::metadata(root.join(names[0])).unwrap().ino(),
            fs::metadata(root.join(names[1])).unwrap().ino()
        );
        for scope in [None, Some("."), Some("new[ab]")] {
            let value = diff_value_at(root, scope).unwrap();
            let diff = value["diff"].as_str().unwrap();
            for index in 0..names.len() {
                assert!(
                    diff.contains(&format!("+NEW_DIRECTORY_FILE_{index}")),
                    "{value}"
                );
            }
            if scope == Some("new[ab]") {
                assert!(!diff.contains("OUTSIDE_NEW_DIRECTORY"));
            }
            assert_eq!(
                value["status"],
                git(
                    root,
                    &[
                        "status",
                        "--porcelain=v1",
                        "--untracked-files=all",
                        "--",
                        scope.unwrap_or(".")
                    ]
                )
            );
            assert!(diff.len() <= MAX_SLASH_DIFF_BYTES);
            assert!(value["status"].as_str().unwrap().len() <= MAX_STATUS_BYTES);
        }
    }

    #[test]
    fn unborn_mixed_changes_use_one_empty_tree_baseline() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        git(root, &["init", "-q"]);
        fs::create_dir(root.join("new[ab]")).unwrap();
        for (name, text) in [
            ("staged", "STAGED_ONLY\n"),
            (r"mixed\file", "INDEX_INTERMEDIATE\n"),
            ("deleted", "STAGED_THEN_DELETED\n"),
            ("old name", "RENAME_INTERMEDIATE\n"),
        ] {
            fs::write(root.join("new[ab]").join(name), text).unwrap();
        }
        git(root, &["add", "."]);
        fs::write(root.join(r"new[ab]/mixed\file"), "FINAL_WORKTREE\n").unwrap();
        fs::remove_file(root.join("new[ab]/deleted")).unwrap();
        git(root, &["mv", "new[ab]/old name", "new[ab]/中文\" renamed"]);
        fs::write(root.join("new[ab]/中文\" renamed"), "FINAL_RENAME\n").unwrap();
        fs::write(root.join("new[ab]/empty file"), "").unwrap();
        for scope in [None, Some("."), Some("new[ab]")] {
            let value = diff_value_at(root, scope).unwrap();
            let diff = value["diff"].as_str().unwrap();
            for expected in ["+STAGED_ONLY", "+FINAL_WORKTREE", "+FINAL_RENAME"] {
                assert_eq!(diff.matches(expected).count(), 1, "{value}");
            }
            for absent in [
                "INDEX_INTERMEDIATE",
                "STAGED_THEN_DELETED",
                "RENAME_INTERMEDIATE",
            ] {
                assert!(!diff.contains(absent), "{value}");
            }
            assert_eq!(diff.matches("new file mode").count(), 4);
            assert_eq!(value["changed"], true);
        }
        let deleted = diff_value_at(root, Some("new[ab]/deleted")).unwrap();
        assert_eq!(deleted["changed"], false);
        assert_eq!(deleted["diff"], "");
        assert!(!deleted["status"].as_str().unwrap().is_empty());
        let empty = diff_value_at(root, Some("new[ab]/empty file")).unwrap();
        assert_eq!(empty["changed"], true);
        assert!(empty["diff"].as_str().unwrap().contains("new file mode"));
    }
}

mod format_card_tests {
    use serde_json::json;
    use zenpi::slash::format::format_view_card;

    #[test]
    fn all_core_slash_views_render_concise_human_cards_without_raw_json() {
        let cases = [
            (
                "/status",
                json!({
                    "session_id": "sess-01",
                    "model": "gpt-5.4",
                    "backend": "openai",
                    "turns": 6,
                    "approval_mode": "read_only"
                }),
            ),
            ("/model", json!({ "command": "model", "model": "gpt-5.4" })),
            (
                "/models",
                json!({
                    "command": "models",
                    "selection": { "model": "gpt-5.4", "provider": "openai" },
                    "models": [
                        { "id": "gpt-5.4", "provider": "openai" },
                        { "id": "claude-sonnet-4-5", "provider": "anthropic" }
                    ]
                }),
            ),
            (
                "/tools",
                json!({ "tools": ["read_file", "edit_file", "bash"] }),
            ),
            (
                "/sessions",
                json!({
                    "sessions": [
                        { "session_id": "s1", "turns": 4, "title": "refactor" },
                        { "session_id": "s2", "turns": 1, "title": "tests" }
                    ]
                }),
            ),
            (
                "/trajectory",
                json!({ "turn_count": 12, "tool_calls": 5, "branches": 2 }),
            ),
            (
                "/budget",
                json!({ "used_tokens": 12400, "max_tokens": 200000, "cost_usd": 0.14 }),
            ),
            (
                "/tasks",
                json!({
                    "tasks": [
                        { "id": "t1", "state": "running", "summary": "cargo clippy" }
                    ]
                }),
            ),
            (
                "/auth",
                json!({ "provider": "openai", "authenticated": true, "mode": "api_key" }),
            ),
            (
                "/help",
                json!({ "command": "help", "text": "/status  Show session status\n/model   Switch model" }),
            ),
            (
                "/cost",
                json!({ "input_tokens": 8000, "output_tokens": 1200, "cached_tokens": 4000, "cost_usd": 0.042 }),
            ),
            (
                "/agent",
                json!({ "agents": [{ "id": "child-1", "state": "running", "model": "gpt-5.4" }] }),
            ),
            (
                "/mail",
                json!({ "messages": [{ "id": "m1", "from": "child-1", "kind": "result" }] }),
            ),
        ];

        for (command, payload) in cases {
            let card = format_view_card(command, &payload);
            let lines: Vec<&str> = card.lines().collect();
            assert!(!card.trim().is_empty(), "{command} rendered empty card");
            assert!(
                (1..=6).contains(&lines.len()),
                "{command} exceeded 1..=6 line card budget ({} lines):\n{card}",
                lines.len()
            );
            assert!(
                !card.contains("\":") && !card.starts_with('{'),
                "{command} leaked raw JSON:\n{card}"
            );
        }
    }
}
