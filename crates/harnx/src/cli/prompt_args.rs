//! `harnx prompt`: the prompt text, and opening the TUI with it.
use super::{stdin_prompt, Cli, Commands};
use anyhow::Result;
use clap::Args;
use harnx_tui::types::InitialPrompt;
use std::path::{Path, PathBuf};

#[derive(Args, Debug, PartialEq, Eq)]
pub struct PromptArgs {
    /// Open the TUI, send the prompt as the first message and stay open
    #[arg(long)]
    pub tui: bool,
    /// Put the prompt in the TUI's composer without sending it
    #[arg(long, requires = "tui")]
    pub draft: bool,
    /// Keep the agent and ID of the session open in the TUI in this file, as JSON
    #[arg(long, requires = "tui", value_name = "PATH")]
    pub session_file: Option<PathBuf>,
    /// Input text
    #[arg(trailing_var_arg = true)]
    pub text: Vec<String>,
}

impl Cli {
    fn tui_prompt_args(&self) -> Option<&PromptArgs> {
        match &self.command {
            Some(Commands::Prompt(args)) if args.tui => Some(args),
            _ => None,
        }
    }

    /// Whether this is `harnx prompt --tui`.
    pub fn is_tui_prompt(&self) -> bool {
        self.tui_prompt_args().is_some()
    }

    /// Check and complete the options of `harnx prompt --tui`; does nothing
    /// for other commands. With an agent but no `--session` it starts a new
    /// session, so the prompt can be sent without the session picker.
    pub fn prepare_tui_prompt(&mut self) -> Result<()> {
        if !self.is_tui_prompt() {
            return Ok(());
        }
        // Not a clap conflict: clap misses a global option given before the
        // subcommand.
        if !self.file.is_empty() {
            anyhow::bail!(
                "--file can't be used with --tui. Attach files in the TUI with .attach or Ctrl+O."
            );
        }
        if self.agent.is_some() && self.session.is_none() {
            self.session = Some(None);
        }
        Ok(())
    }

    /// What `harnx prompt --tui` opens the TUI with, given the prompt text.
    pub fn initial_prompt(&self, text: Option<String>) -> Option<InitialPrompt> {
        let draft = self.tui_prompt_args().is_some_and(|args| args.draft);
        text.map(if draft {
            InitialPrompt::Draft
        } else {
            InitialPrompt::Send
        })
    }

    /// Where `harnx prompt --tui` keeps the open session's agent and ID.
    pub fn session_file(&self) -> Option<&Path> {
        self.tui_prompt_args()?.session_file.as_deref()
    }

    /// The prompt text from the arguments, or else from a non-terminal stdin.
    pub fn text(&self) -> Result<Option<String>> {
        self.text_or_else(stdin_prompt::read_non_terminal_stdin)
    }

    /// Prompt arguments win and leave stdin unread: a caller that passes the
    /// prompt as arguments often leaves stdin an open pipe that never reaches
    /// EOF (agent shell tools, CI steps, `ssh host harnx ...`).
    pub(super) fn text_or_else(
        &self,
        read_stdin: impl FnOnce() -> Result<String>,
    ) -> Result<Option<String>> {
        let text_args = match &self.command {
            Some(Commands::Prompt(args)) => &args.text,
            _ => &self.text,
        };
        if !text_args.is_empty() {
            let text = text_args.join(" ");
            let blank_tui_prompt = self.is_tui_prompt() && text.trim().is_empty();
            return Ok((!blank_tui_prompt).then_some(text));
        }
        // The TUI's stdin is its keyboard.
        if self.is_tui_prompt() {
            return Ok(None);
        }
        let stdin_text = read_stdin()?;
        let trimmed = stdin_text.trim();
        Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
    }
}
