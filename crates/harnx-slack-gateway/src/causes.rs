// SPDX-License-Identifier: MIT OR Apache-2.0

//! Errors in the log, without what people wrote.

use std::error::Error;

/// What went wrong and why, for the log.
pub fn causes(error: &anyhow::Error) -> String {
    let causes: Vec<_> = error.chain().map(describe).collect();
    causes.join(": ")
}

fn describe(error: &(dyn Error + 'static)) -> String {
    // These quote what they can't read, which may be a prompt.
    if error.is::<serde_json::Error>() || error.is::<serde_yaml::Error>() {
        return "unreadable data".to_owned();
    }
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn the_log_never_quotes_stored_data() {
        let json = serde_json::from_str::<u8>("\"private\"").unwrap_err();
        let yaml = serde_yaml::from_str::<u8>("private").unwrap_err();
        assert!(json.to_string().contains("private"));
        assert!(yaml.to_string().contains("private"));
        for error in [anyhow::Error::new(json), anyhow::Error::new(yaml)] {
            let error = Err::<(), _>(error).context("read the log").unwrap_err();
            assert_eq!(causes(&error), "read the log: unreadable data");
        }
    }
}
