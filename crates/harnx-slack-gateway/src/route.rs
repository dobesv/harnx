// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which agent a message is for.

use harnx_core::cid_url::SessionRef;

const PREFIX: &str = "harnx/";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route<'a> {
    Default(&'a str),
    /// The message began with `harnx/<agent>:`.
    Named {
        agent: &'a str,
        /// What follows, which may be nothing.
        text: &'a str,
    },
}

pub fn parse_route(text: &str) -> Route<'_> {
    named(text).unwrap_or(Route::Default(text))
}

fn named(text: &str) -> Option<Route<'_>> {
    let (agent, text) = text.strip_prefix(PREFIX)?.split_once(':')?;
    // harnx creates no session for an agent whose name has other characters.
    SessionRef::validate_agent(Some(agent)).ok()?;
    let text = text.trim_start();
    Some(Route::Named { agent, text })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_names_the_agent() {
        for (text, agent, rest) in [
            ("harnx/coder: fix it", "coder", "fix it"),
            ("harnx/coder:fix it", "coder", "fix it"),
            ("harnx/dev/Code_2-x: fix it", "dev/Code_2-x", "fix it"),
            ("harnx/coder: note: fix it", "coder", "note: fix it"),
            ("harnx/coder: fix\n\nthis\n", "coder", "fix\n\nthis\n"),
            ("harnx/coder:\nfix it", "coder", "fix it"),
            ("harnx/coder:", "coder", ""),
            ("harnx/coder: \n", "coder", ""),
        ] {
            let expected = Route::Named { agent, text: rest };
            assert_eq!(parse_route(text), expected, "{text:?}");
        }
    }

    #[test]
    fn any_other_text_is_for_the_default_agent() {
        for text in [
            "",
            "hello",
            "harnx/coder fix it",
            "harnx/: fix it",
            "harnx/my agent: fix it",
            "harnx/coder@shared: fix it",
            "harnx/v1.2: fix it",
            "see harnx/coder: it",
            " harnx/coder: fix it",
            "Harnx/coder: fix it",
            "harnx:coder: fix it",
        ] {
            assert_eq!(parse_route(text), Route::Default(text));
        }
    }
}
