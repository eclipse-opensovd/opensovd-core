// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! The TOML file that lists the upstream SOVD servers of a server.
//!
//! ```toml
//! [[upstream]]
//! url = "http://localhost:20002/vehicle/v15"
//!
//! [[upstream]]
//! url = "unix:///run/other.sock:/sovd"
//! connect_timeout = 2
//! request_timeout = 0
//! ```
//!
//! The file only describes the upstreams. What a URL may be and what the
//! timeouts default to is up to the server that reads it.

use serde::Deserialize;

/// The upstreams of an upstream configuration file, in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamFile {
    /// The `[[upstream]]` tables. Their order is the order of the upstreams.
    #[serde(default)]
    pub upstream: Vec<UpstreamEntry>,
}

/// One `[[upstream]]` table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamEntry {
    /// Base URL of the upstream's API.
    pub url: String,
    /// Seconds to wait for a connection, instead of the server's default.
    pub connect_timeout: Option<u64>,
    /// Seconds to wait for the answer to a discovery request, instead of the
    /// server's default.
    pub discovery_timeout: Option<u64>,
    /// Seconds to wait for the head of a forwarded request's response, 0 for
    /// none, instead of the server's default.
    pub request_timeout: Option<u64>,
}

/// An upstream configuration file that is not valid.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct UpstreamFileError(String);

impl UpstreamFile {
    /// Parses the TOML text of an upstream configuration file.
    ///
    /// # Errors
    ///
    /// Returns an error naming the line of a syntax error, an unknown key, a
    /// missing `url`, or a timeout that is no whole number of seconds.
    pub fn parse(text: &str) -> Result<Self, UpstreamFileError> {
        toml::from_str(text).map_err(|error| UpstreamFileError(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstreams_keep_their_order_and_timeouts() {
        let file = UpstreamFile::parse(
            r#"
[[upstream]]
url = "http://a:1/x"

[[upstream]]
url = "unix:/run/b.sock:/y"
connect_timeout = 2
discovery_timeout = 3
request_timeout = 0
"#,
        )
        .unwrap();

        let entry = |url: &str, timeouts: [Option<u64>; 3]| UpstreamEntry {
            url: url.to_owned(),
            connect_timeout: timeouts[0],
            discovery_timeout: timeouts[1],
            request_timeout: timeouts[2],
        };
        assert_eq!(
            file.upstream,
            [
                entry("http://a:1/x", [None; 3]),
                entry("unix:/run/b.sock:/y", [Some(2), Some(3), Some(0)]),
            ]
        );
    }

    #[test]
    fn an_empty_file_has_no_upstreams() {
        assert_eq!(UpstreamFile::parse("").unwrap(), UpstreamFile::default());
    }

    #[test]
    fn unknown_keys_are_refused() {
        for text in [
            "[[upstream]]\nurl = \"http://a\"\nplacement = \"nested\"\n",
            "[[upstream]]\nurl = \"http://a\"\nconnect_timeout_ms = 5\n",
            "extra = 1\n[[upstream]]\nurl = \"http://a\"\n",
        ] {
            assert!(UpstreamFile::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_url_is_required() {
        let error = UpstreamFile::parse("[[upstream]]\nconnect_timeout = 5\n").unwrap_err();
        assert!(error.to_string().contains("url"), "{error}");
    }

    #[test]
    fn timeouts_are_whole_seconds() {
        for value in ["-1", "1.5", "\"5\"", "true"] {
            let text = format!("[[upstream]]\nurl = \"http://a\"\nrequest_timeout = {value}\n");
            assert!(UpstreamFile::parse(&text).is_err(), "{value}");
        }
    }
}
