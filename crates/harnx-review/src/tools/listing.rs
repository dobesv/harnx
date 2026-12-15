// SPDX-License-Identifier: MIT OR Apache-2.0

//! `--list-tools` output for `harnx config check`.

use super::{specs, TOOLSET_NAME};
use harnx_toolset::listing::{ListingFormat, ToolListing, LIST_FORMAT_FLAG, LIST_TOOLS_FLAG};

/// `--list-tools [--format text|json]` as native tool servers take it, so
/// `harnx config check` can read the toolset without NATS or GitHub. Other
/// arguments (a tool server entry's own args) are ignored.
pub fn requested_listing(args: &[String]) -> anyhow::Result<Option<ListingFormat>> {
    if !args.iter().any(|arg| arg == LIST_TOOLS_FLAG) {
        return Ok(None);
    }
    let prefix = format!("{LIST_FORMAT_FLAG}=");
    let format = args.iter().enumerate().find_map(|(index, arg)| {
        if arg == LIST_FORMAT_FLAG {
            Some(args.get(index + 1).map(String::as_str).unwrap_or_default())
        } else {
            arg.strip_prefix(&prefix)
        }
    });
    match format {
        None | Some("text") => Ok(Some(ListingFormat::Text)),
        Some("json") => Ok(Some(ListingFormat::Json)),
        Some(other) => {
            anyhow::bail!("invalid {LIST_FORMAT_FLAG} value '{other}': use text or json")
        }
    }
}

/// The listing `requested_listing` asked for, as the registry would advertise it.
pub fn render_listing(format: ListingFormat) -> anyhow::Result<String> {
    let listing = ToolListing {
        server: TOOLSET_NAME.to_owned(),
        tools: specs::all(),
    };
    Ok(match format {
        ListingFormat::Text => listing.render_text(),
        ListingFormat::Json => serde_json::to_string_pretty(&listing)? + "\n",
    })
}
