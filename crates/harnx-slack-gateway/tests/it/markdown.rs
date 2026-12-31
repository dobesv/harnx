// SPDX-License-Identifier: MIT OR Apache-2.0

//! Generated Markdown, and what a reader sees of it. The unit tests of the library use this too.

pub const FAMILY: &str = "👩\u{200d}👩\u{200d}👧";

/// A small generator, so that failures can be repeated.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed * 0x9E37_79B9)
    }

    pub fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % limit
    }

    fn pick<'a>(&mut self, choices: &[&'a str]) -> &'a str {
        choices[self.below(choices.len())]
    }

    fn line(&mut self) -> String {
        let words = [
            "a",
            "word",
            "é",
            "日本語",
            FAMILY,
            "e\u{301}",
            "`x`",
            "**b**",
            "longerword",
        ];
        let spaces = [" ", " ", " ", "  ", ""];
        let mut line = self.pick(&["", "", "  ", "- "]).to_owned();
        for _ in 0..self.below(12) {
            line += self.pick(&words);
            line += self.pick(&spaces);
        }
        line
    }

    pub fn text(&mut self) -> String {
        let mut text = String::new();
        for _ in 0..1 + self.below(8) {
            let marker = self.pick(&["", "", "```", "~~~", "````"]);
            if !marker.is_empty() {
                text += &format!("{marker}{}\n", self.pick(&["", "rust", "sh"]));
            }
            for _ in 0..self.below(5) {
                text += &format!("{}\n", self.line());
            }
            if !marker.is_empty() {
                text += &format!("{marker}\n");
            }
            text += self.pick(&["", "\n", "\n\n"]);
        }
        text.truncate(text.len() - self.below(2).min(text.len()));
        text
    }
}

/// Every character that shows, with the language of the code block it is in. Backticks and
/// tildes are left out, because a fence may be sent twice when it came in pieces.
pub fn shown(messages: &[String]) -> Vec<(char, Option<String>)> {
    let mut shown = Vec::new();
    for message in messages {
        let mut code: Option<(String, String)> = None;
        for line in message.lines() {
            let bare = line.trim();
            let info = bare.trim_start_matches(['`', '~']);
            let marker = &bare[..bare.len() - info.len()];
            match &code {
                Some((open, _)) if info.is_empty() && marker.starts_with(open.as_str()) => {
                    code = None;
                }
                None if marker.len() >= 3 => code = Some((marker.into(), info.into())),
                _ => {
                    let language = code.as_ref().map(|(_, language)| language.clone());
                    let characters = line.chars().filter(|character| {
                        !character.is_whitespace() && !"`~".contains(*character)
                    });
                    shown.extend(characters.map(|character| (character, language.clone())));
                }
            }
        }
    }
    shown
}
