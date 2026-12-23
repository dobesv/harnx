use super::*;
use crate::FsToolset;
use directory_search::script_value;
use harnx_toolset::ToolInvokeError;
use tokio_util::sync::CancellationToken;

async fn ranked(server: &FsServer, mut args: Value) -> Value {
    args["mode"] = json!("ranked");
    script_value(server, "grep", args).await
}

#[tokio::test]
async fn native_grep_defaults_to_regex_even_for_multiword_queries() {
    let dir = TestDir::new();
    write_fixture(&dir, "a.txt", "one TWO[\none two\none two\n");
    let tools = FsToolset::new(rwx_allowlist([dir.path().to_path_buf()]));
    let invoke = |args| tools.invoke("grep", args, CancellationToken::new());
    let mut args = json!({"pattern":"one tw."});
    let default = invoke(args.clone()).await.unwrap();
    assert_eq!(
        default["content"][0]["text"],
        "a.txt:2: one two\na.txt:3: one two"
    );
    args["mode"] = json!("regex");
    let regex = invoke(args).await.unwrap();
    assert_eq!(default["content"], regex["content"]);

    let literal = invoke(json!({"mode":"ranked","pattern":"two ["}))
        .await
        .unwrap();
    let text = literal["content"][0]["text"].as_str().unwrap();
    assert!(
        text.lines().any(|line| line == "a.txt:1: one TWO["),
        "{text}"
    );
    assert!(!text.contains("a.txt:2:") && !text.contains("a.txt:3:"));
}

#[tokio::test]
async fn output_budget_drops_context_before_hits_and_accounts_for_json_escaping() {
    let dir = TestDir::new();
    let padding = format!("{}\n", "\"".repeat(400)).repeat(20);
    for i in 0..10 {
        write_fixture(
            &dir,
            &format!("{i}.txt"),
            format!("{padding}needle\n{padding}"),
        );
    }
    let server = make_server(dir.path());
    let fields = ranked(
        &server,
        json!({"pattern":"needle", "max_results":10, "context_lines":20}),
    )
    .await;
    let hits = fields["matches"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["context"] != true)
        .collect::<Vec<_>>();
    assert_eq!(hits.len(), 10);
    assert!(hits
        .iter()
        .all(|r| r["line"] == 21 && r["text"] == "needle"));
    assert!(!fields["notes"].as_array().unwrap().is_empty());
    assert!(serde_json::to_vec(&fields).unwrap().len() <= DEFAULT_MAX_BYTES);

    let args = json!({"mode":"ranked", "pattern":"needle", "max_results":10, "context_lines":20});
    let model = server
        .invoke_tool_value("grep", args, ResultStyle::Model)
        .await
        .unwrap();
    assert!(serde_json::to_vec(&model).unwrap().len() <= DEFAULT_MAX_BYTES);
    let text = text_content(&model);
    assert_eq!(text.matches(":21: needle").count(), 10);
    assert!(text.contains("output truncated"));
}

#[tokio::test]
async fn invalid_modes_queries_globs_and_explicit_targets_are_recoverable_errors() {
    let dir = TestDir::new();
    let other = TestDir::new();
    let denied = write_fixture(&other, "no.txt", "needle");
    let binary = write_fixture(&dir, "blob.bin", b"needle\x00");
    let tools = FsToolset::new(rwx_allowlist([dir.path().to_path_buf()]));
    for args in [
        json!({"mode":"fuzzy", "pattern":"needle"}),
        json!({"pattern":"["}),
        json!({"mode":"regex", "pattern":"["}),
        json!({"mode":"ranked"}),
        json!({"mode":"ranked", "pattern":" \t\n"}),
        json!({"mode":"ranked", "pattern":"a b c d e f g h i j k l m"}),
        json!({"mode":"ranked", "pattern":"é".repeat(513)}),
        json!({"mode":"ranked", "pattern":"needle", "include":"["}),
        json!({"mode":"ranked", "pattern":"needle", "path":binary}),
        json!({"mode":"ranked", "pattern":"needle", "path":denied}),
        json!({"mode":"ranked", "pattern":"needle", "path":dir.path().join("missing")}),
    ] {
        let result = tools
            .invoke("grep", args.clone(), CancellationToken::new())
            .await;
        assert!(
            matches!(result, Err(ToolInvokeError::Recoverable(_))),
            "{args}: {result:?}"
        );
    }
}

#[tokio::test]
async fn ranked_limits_count_hits_and_direct_files_ignore_the_directory_filter() {
    let dir = TestDir::new();
    let path = write_fixture(
        &dir,
        "notes.txt",
        "tag[\nunrelated\nbefore\nTag[Blue]\nafter\n",
    );
    let server = make_server(dir.path());
    let args = json!({
        "path":path, "include":"*.rs", "pattern":"tag[\tblue]", "context_lines":1,
        "max_results":1
    });
    let fields = ranked(&server, args).await;
    assert_eq!(fields["exit_code"], 0);
    assert_eq!(fields["notes"], json!([]));
    let rows = fields["matches"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for (i, text) in ["before", "Tag[Blue]", "after"].iter().enumerate() {
        assert_eq!(rows[i]["path"], json!(path));
        assert_eq!(rows[i]["line"], i + 3);
        assert_eq!(rows[i]["text"], json!(text));
        assert_eq!(rows[i]["context"] == true, i != 1);
    }
}

#[tokio::test]
async fn ranked_directory_search_filters_by_basename_and_requires_a_content_hit() {
    let dir = TestDir::new();
    for name in ["nested", "target"] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
    }
    let hit = write_fixture(&dir, "nested/lib.rs", "checkFlag[0]\n");
    write_fixture(&dir, "target/more.rs", "flag[0]");
    write_fixture(&dir, ".hidden.rs", "flag[0]");
    write_fixture(&dir, "ignored.md", "flag[0]");
    write_fixture(&dir, "flag[0].rs", "unrelated");
    write_fixture(&dir, "regex.rs", "flag0");
    write_fixture(&dir, "binary.rs", b"flag[0]\x00");
    let server = make_server(dir.path());
    let mut args = json!({"pattern":"flag[0]", "include":"*.rs"});
    let fields = ranked(&server, args.clone()).await;
    let rows = fields["matches"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let path = rows[0]["path"].as_str().unwrap();
    assert_eq!(
        Path::new(path).canonicalize().unwrap(),
        hit.canonicalize().unwrap()
    );
    let read = script_value(&server, "read", json!({"path":path})).await;
    assert_eq!(read["text"], "checkFlag[0]\n");

    args["ignore_case"] = json!(false);
    let miss = ranked(&server, args).await;
    assert_eq!(miss["matches"], json!([]));
    assert_eq!(miss["exit_code"], 1);
}

#[tokio::test]
async fn repeated_search_tracks_new_matches_renames_deletions_and_edits() {
    let dir = TestDir::new();
    let server = make_server(dir.path());
    let original = write_fixture(&dir, "a.txt", "needle");
    let caller = write_fixture(&dir, "b.txt", "other");
    let search = || ranked(&server, json!({"pattern":"needle", "path":dir.path()}));
    assert_eq!(search().await["matches"].as_array().unwrap().len(), 1);

    std::fs::write(&caller, "line one\nnew needle").unwrap();
    assert_eq!(search().await["matches"].as_array().unwrap().len(), 2);
    let moved = dir.path().join("moved.txt");
    std::fs::rename(&caller, &moved).unwrap();
    let fields = search().await;
    let rows = fields["matches"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .any(|r| Path::new(r["path"].as_str().unwrap()) == moved
            && r["line"] == 2
            && r["text"] == "new needle"));

    std::fs::remove_file(&moved).unwrap();
    assert_eq!(search().await["matches"].as_array().unwrap().len(), 1);
    std::fs::write(original, "absent").unwrap();
    let empty = search().await;
    assert_eq!(empty["matches"], json!([]));
    assert_eq!(empty["exit_code"], 1);
    assert_eq!(empty["notes"], json!([]));

    write_fixture(&dir, "fresh.txt", "needle");
    let zero = ranked(&server, json!({"pattern":"needle","max_results":0})).await;
    assert_eq!(zero["matches"], json!([]));
    assert_eq!(zero["exit_code"], 0);
    assert!(!zero["notes"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn ranked_considers_all_files_even_at_one_hit_and_reserves_docs_and_tests_by_default() {
    let dir = TestDir::new();
    let server = make_server(dir.path());
    for i in 0..6 {
        write_fixture(&dir, &format!("mod{i}.rs"), "fn check_folder_move() {}");
    }
    std::fs::create_dir(dir.path().join("tests")).unwrap();
    write_fixture(&dir, "tests/check.rs", "fn test_move() {}");
    write_fixture(&dir, "guide.md", "# Safety\nA cycle is forbidden.");
    let query = "folder move cycle";
    // Regex grep stops at max_results + 1. Rotate through more files than that
    // so the strongest hit has to fall outside its prefix in a stable walk.
    for i in [0, 3, 5] {
        let name = format!("mod{i}.rs");
        let path = write_fixture(&dir, &name, "fn assertNoFolderMoveCycles() {}");
        let top = ranked(&server, json!({"pattern":query, "max_results":1})).await;
        assert_eq!(top["matches"].as_array().unwrap().len(), 1);
        assert!(Path::new(top["matches"][0]["path"].as_str().unwrap()).ends_with(name));
        assert!(!top["notes"].as_array().unwrap().is_empty());
        std::fs::write(path, "fn check_folder_move() {}").unwrap();
    }

    let fields = ranked(&server, json!({"pattern":query})).await;
    let rows = fields["matches"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows.iter().filter(|r| r["group"] == "code").count(), 3);
    let docs = rows.iter().find(|r| r["group"] == "docs").unwrap();
    assert_eq!(docs["text"], "A cycle is forbidden.");
    assert!(docs["symbol"].as_str().unwrap().contains("Safety"));
    assert!(rows
        .iter()
        .any(|r| r["group"] == "tests" && r["text"] == "fn test_move() {}"));
}

#[cfg(unix)]
#[tokio::test]
async fn ranked_walk_skips_file_and_directory_symlinks() {
    let dir = TestDir::new();
    let outside = TestDir::new();
    let file = write_fixture(&outside, "outside.txt", "needle");
    std::os::unix::fs::symlink(file, dir.path().join("linked.txt")).unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("subdir")).unwrap();
    let fields = ranked(&make_server(dir.path()), json!({"pattern":"needle"})).await;
    assert_eq!(fields["exit_code"], 1);
    assert_eq!(fields["matches"], json!([]));
}

#[cfg(unix)]
#[tokio::test]
async fn grep_modes_resolve_a_symlinked_default_grant_and_skip_fifos() {
    use rustix::fs::{mkfifoat, Mode, CWD};

    let dir = TestDir::new();
    let grant = dir.path().join("grant");
    let root = dir.path().join("real");
    std::fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(&root, &grant).unwrap();
    let target = root.join("sample.txt");
    std::fs::write(&target, "needle").unwrap();
    mkfifoat(CWD, root.join("pipe"), Mode::RUSR | Mode::WUSR).unwrap();
    let mut allowlist = ResolvedAllowlist::new();
    allowlist.insert_read(&grant);
    let server = FsServer::new(allowlist);
    for mode in ["regex", "ranked"] {
        let args = json!({"mode":mode,"pattern":"needle"});
        let fields = script_value(&server, "grep", args).await;
        assert_eq!(fields["exit_code"], 0, "{mode}: {fields}");
        assert_eq!(fields["matches"].as_array().unwrap().len(), 1);
        let path = Path::new(fields["matches"][0]["path"].as_str().unwrap());
        assert_eq!(path.canonicalize().unwrap(), target.canonicalize().unwrap());
        if mode == "regex" {
            assert_eq!(path, grant.join("sample.txt"));
        }
    }
}
