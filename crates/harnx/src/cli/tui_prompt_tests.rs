//! `harnx prompt --tui`: what it opens the TUI with.
use super::*;
use harnx_tui::types::InitialPrompt;

fn parse(args: &[&str]) -> Cli {
    Cli::try_parse_from(["harnx"].iter().chain(args)).unwrap()
}

fn unread_stdin() -> Result<String> {
    panic!("stdin was read")
}

#[test]
fn tui_prompt_keeps_text_after_the_separator() {
    let text = "- item one\n- item \"two\"";
    let cli = parse(&["prompt", "--tui", "-a", "foo", "--", text]);
    assert_eq!(cli.agent.as_deref(), Some("foo"));
    assert!(cli.is_tui_prompt());
    assert_eq!(
        cli.text_or_else(unread_stdin).unwrap().as_deref(),
        Some(text)
    );
}

#[test]
fn tui_prompt_without_text_leaves_stdin_unread() {
    for args in [
        &["prompt", "--tui"][..],
        &["prompt", "--tui", "--", ""],
        &["prompt", "--tui", "--", "  "],
    ] {
        assert_eq!(
            parse(args).text_or_else(unread_stdin).unwrap(),
            None,
            "{args:?}"
        );
    }
}

#[test]
fn tui_prompt_starts_a_new_session_for_its_agent() {
    for (args, expected) in [
        (&["prompt", "--tui", "-a", "foo"][..], Some(None)),
        (
            &["prompt", "--tui", "-a", "foo", "-s", "bar"],
            Some(Some("bar".to_string())),
        ),
        (&["prompt", "--tui"], None),
    ] {
        let mut cli = parse(args);
        cli.prepare_tui_prompt().unwrap();
        assert_eq!(cli.session, expected, "{args:?}");
    }
}

#[test]
fn tui_prompt_rejects_files() {
    for args in [
        &["-f", "a.txt", "prompt", "--tui"][..],
        &["prompt", "--tui", "-f", "a.txt"],
    ] {
        let error = parse(args).prepare_tui_prompt().unwrap_err().to_string();
        assert!(
            error.contains("--file") && error.contains("--tui"),
            "{error}"
        );
    }
}

#[test]
fn one_shot_prompt_is_not_a_tui_prompt() {
    let mut cli = parse(&["prompt", "-a", "foo", "hello"]);
    assert!(!cli.is_tui_prompt());
    cli.prepare_tui_prompt().unwrap();
    assert_eq!(cli.session, None);
}

#[test]
fn tui_prompt_draft_is_not_sent() {
    let text = || Some("x".to_string());
    assert_eq!(
        parse(&["prompt", "--tui", "--draft", "--", "x"]).initial_prompt(text()),
        Some(InitialPrompt::Draft("x".into()))
    );
    assert_eq!(
        parse(&["prompt", "--tui", "--", "x"]).initial_prompt(text()),
        Some(InitialPrompt::Send("x".into()))
    );
    assert_eq!(parse(&["prompt", "--tui"]).initial_prompt(None), None);
    assert!(Cli::try_parse_from(["harnx", "prompt", "--draft", "--", "x"]).is_err());
}

#[test]
fn session_file_needs_the_tui() {
    let cli = parse(&["prompt", "--tui", "--session-file", "/tmp/open.json"]);
    assert_eq!(
        cli.session_file(),
        Some(std::path::Path::new("/tmp/open.json"))
    );
    assert_eq!(parse(&["prompt", "--tui"]).session_file(), None);
    assert!(Cli::try_parse_from(["harnx", "prompt", "--session-file", "x", "--", "x"]).is_err());
}
