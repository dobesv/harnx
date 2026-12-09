//! Line and byte positions in a result body.

/// A body split into numbered lines. Line `n` (from 1) runs from
/// `starts[n-1]` to `ends[n-1]`, without its `\n` (or `\r\n`). A trailing
/// newline doesn't start another line, so `"a\nb\n"` has two lines and an
/// empty body none.
pub(super) struct BodyText<'a> {
    pub(super) body: &'a str,
    starts: Vec<usize>,
    ends: Vec<usize>,
}

impl<'a> BodyText<'a> {
    pub(super) fn new(body: &'a str) -> Self {
        let mut starts = Vec::new();
        let mut ends = Vec::new();
        let mut start = 0;
        for line in body.split_inclusive('\n') {
            let content = line
                .strip_suffix('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line))
                .unwrap_or(line);
            starts.push(start);
            ends.push(start + content.len());
            start += line.len();
        }
        Self { body, starts, ends }
    }

    pub(super) fn total_lines(&self) -> usize {
        self.starts.len()
    }

    /// Line `n` (from 1) without its line ending.
    pub(super) fn line(&self, n: usize) -> &'a str {
        &self.body[self.starts[n - 1]..self.ends[n - 1]]
    }

    pub(super) fn line_start(&self, n: usize) -> usize {
        self.starts[n - 1]
    }

    pub(super) fn line_end(&self, n: usize) -> usize {
        self.ends[n - 1]
    }

    /// The line holding byte `position` (from 1); the last line for the end
    /// of the body.
    pub(super) fn line_of(&self, position: usize) -> usize {
        self.starts
            .partition_point(|&start| start <= position)
            .max(1)
    }
}

/// The last character boundary at or before `position`.
pub(super) fn floor_boundary(text: &str, mut position: usize) -> usize {
    position = position.min(text.len());
    while !text.is_char_boundary(position) {
        position -= 1;
    }
    position
}

/// The first character boundary at or after `position`.
pub(super) fn ceil_boundary(text: &str, mut position: usize) -> usize {
    position = position.min(text.len());
    while !text.is_char_boundary(position) {
        position += 1;
    }
    position
}
