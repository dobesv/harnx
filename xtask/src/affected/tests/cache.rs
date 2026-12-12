use super::*;
use crate::affected::test::{parse_args, run_suites, TestCache};

impl Fixture {
    fn cache(&self) -> TestCache {
        TestCache {
            path: self.scratch.path().join("passes.json"),
            context: [0; 32],
        }
    }

    fn verify(&self, force: bool, nextest: impl FnOnce(&Selection) -> Result<()>) -> Result<()> {
        run_suites(&self.root(), "HEAD", self.cache(), force, nextest)
    }

    fn expect_run(&self, expected: Option<Selection>) {
        let mut ran = None;
        self.verify(false, |selected| {
            ran = Some(selected.cargo_args());
            Ok(())
        })
        .unwrap();
        assert_eq!(ran, expected.map(|s| s.cargo_args()));
    }
}

#[test]
fn empty_and_cached_selections_never_start_nextest() {
    let repo = Fixture::new();
    repo.expect_run(None);
    repo.write("lib/src/lib.rs", "pub fn f() {}");
    repo.expect_run(Some(names(&["lib", "app"])));
    repo.git(&["add", "lib/src/lib.rs"]);
    repo.expect_run(None);
    repo.write("tool/src/lib.rs", "// independent");
    repo.expect_run(Some(names(&["tool"])));
    repo.expect_run(None);
    repo.write("tool/src/lib.rs", "");
    repo.expect_run(None);
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(repo.cache().path).unwrap()).unwrap();
    assert_eq!(saved["packages"], serde_json::json!(["app", "lib"]));
    assert!(saved["files"].get("tool/src/lib.rs").is_none());
    repo.write("lib/src/lib.rs", "pub fn g() {}");
    repo.expect_run(Some(names(&["lib", "app"])));
    repo.expect_run(None);
}

#[test]
fn workspace_passes_invalidate_for_hidden_inputs_and_reverts() {
    let repo = Fixture::with_rules(
        r#"
        [[test-edge]]
        on-affected = ["tool"]
        test = ["app"]
        [[determinator.path-rule]]
        globs = ["fixtures/**"]
        mark-changed = []
        [[test-path]]
        globs = ["fixtures/**"]
        test = ["lib"]
    "#,
    );
    repo.write("unowned", "all");
    repo.expect_run(Some(Selection::Workspace));
    repo.expect_run(None);
    repo.write("tool/src/lib.rs", "pub fn tool() {}");
    repo.expect_run(Some(names(&["tool", "app"])));
    repo.write("tool/src/lib.rs", "");
    repo.expect_run(Some(names(&["tool", "app"])));
    let fixture = "fixtures/café.txt";
    repo.write(fixture, "one");
    repo.expect_run(Some(names(&["lib"])));
    repo.write(fixture, "two");
    repo.expect_run(Some(names(&["lib"])));
    fs::remove_file(repo.root().join(fixture)).unwrap();
    repo.expect_run(Some(names(&["lib"])));
    repo.write_manifest("tool", "lib = { path = \"../lib\" }\n");
    package_graph(&repo.root()).unwrap();
    repo.expect_run(Some(Selection::Workspace));
}

#[test]
fn failures_force_and_corrupt_state_cannot_supply_a_pass() {
    let repo = Fixture::new();
    repo.write("app/src/lib.rs", "// change");
    let expected = || Some(names(&["app"]));
    repo.verify(false, |_| bail!("failure")).unwrap_err();
    repo.expect_run(expected());
    repo.verify(true, |_| bail!("forced failure")).unwrap_err();
    repo.expect_run(expected());
    fs::write(repo.cache().path, b"truncated").unwrap();
    repo.expect_run(expected());
    run_suites(
        &repo.root(),
        "HEAD",
        TestCache {
            context: [1; 32],
            ..repo.cache()
        },
        false,
        |_| bail!("different toolchain"),
    )
    .unwrap_err();
}

#[test]
fn changes_during_a_run_are_never_cached() {
    let repo = Fixture::new();
    repo.write("tool/src/lib.rs", "// initial");
    let err = repo
        .verify(false, |_| {
            repo.write("tool/src/lib.rs", "// edited");
            Ok(())
        })
        .unwrap_err();
    assert!(err.to_string().contains("working tree changed"));
    repo.expect_run(Some(names(&["tool"])));
}

#[test]
fn accepts_force_and_base_but_no_partial_nextest_runs() {
    parse_args(&["--force".into(), "--base".into(), "HEAD".into()]).unwrap();
    assert!(parse_args(&["--base".into(), "--force".into(), "HEAD".into()]).is_err());
    assert!(parse_args(&["--base".into()]).is_err());
    assert!(parse_args(&["-E".into(), "test(~one)".into()]).is_err());
    assert!(parse_args(&["--stress-count=20".into()]).is_err());
}
