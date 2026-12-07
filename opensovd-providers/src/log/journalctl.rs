// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Read logs for a configured systemd unit through `journalctl`.
//!
//! Enable the `journalctl` feature and attach a provider to an app or component:
//!
//! ```ignore
//! let logs = JournalctlLogProvider::new("APP01.service")?;
//! let app = App::new("APP01", "APP01").with_log_provider(logs);
//! let ecu = Component::new("ECU01", "ECU01")
//!     .with_log_provider(JournalctlLogProvider::system());
//! ```

use std::process::Stdio;

use async_trait::async_trait;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use opensovd_core::{
    LogConfiguration, LogContext, LogEntry, LogError, LogFilter, LogProvider, LogResult,
    LogSeverity, LogStream,
};
use serde_json::{Map, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    process::Command,
};

const DEFAULT_MAX_ENTRIES: usize = 1000;
const MAX_ENTRY_BYTES: usize = 64 * 1024;
const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const OUTPUT_FIELDS: &str =
    "MESSAGE,PRIORITY,_HOSTNAME,_SYSTEMD_UNIT,SYSLOG_IDENTIFIER,_COMM,_PID,SYSLOG_FACILITY";

/// A read-only SOVD log provider for a systemd unit or the local system journal.
///
/// The unit is supplied explicitly when creating the provider; it is passed
/// directly as a process argument and is never interpreted by a shell.
/// Snapshot reads return up to 1000 most recent entries by default. Live
/// streams return that initial snapshot and then follow new journal entries.
/// A stream filtered by `created-before` is finite and returns a snapshot only.
#[derive(Clone, Debug)]
pub struct JournalctlLogProvider {
    unit: Option<String>,
    max_entries: usize,
}

impl JournalctlLogProvider {
    /// Create a provider for a systemd unit, with a default snapshot limit of
    /// 1000 entries.
    ///
    /// # Errors
    ///
    /// Returns an error if `unit` is empty.
    pub fn new(unit: impl Into<String>) -> LogResult<Self> {
        let unit = unit.into();
        if unit.is_empty() {
            return Err(LogError::InvalidRequest(
                "systemd unit name must not be empty".into(),
            ));
        }

        Ok(Self {
            unit: Some(unit),
            max_entries: DEFAULT_MAX_ENTRIES,
        })
    }

    /// Read the local system journal, including entries without a systemd unit.
    #[must_use]
    pub fn system() -> Self {
        Self {
            unit: None,
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }

    /// Set the maximum number of entries returned by a snapshot or included
    /// as the initial entries of a live stream.
    ///
    /// # Errors
    ///
    /// Returns an error if `max_entries` is zero.
    pub fn with_max_entries(mut self, max_entries: usize) -> LogResult<Self> {
        if max_entries == 0 {
            return Err(LogError::InvalidRequest(
                "maximum log entries must be greater than zero".into(),
            ));
        }
        self.max_entries = max_entries;
        Ok(self)
    }

    fn command_args(&self, filter: &LogFilter, follow: bool) -> Vec<String> {
        let mut args = vec![
            "--no-pager".into(),
            "--output=json".into(),
            format!("--output-fields={OUTPUT_FIELDS}"),
            "--all".into(),
        ];
        if let Some(unit) = &self.unit {
            args.push(format!("--unit={unit}"));
        }

        if follow {
            args.push("--no-tail".into());
        } else {
            args.push("--reverse".into());
            args.push("--no-tail".into());
        }
        if !follow && let Some(created_after) = filter.created_after {
            args.push(format!(
                "--since={}",
                created_after.strftime("%Y-%m-%d %H:%M:%S%.6f UTC")
            ));
        }
        if let Some(created_before) = filter.created_before {
            args.push(format!(
                "--until={}",
                created_before.strftime("%Y-%m-%d %H:%M:%S%.6f UTC")
            ));
        }
        if follow {
            args.push("--follow".into());
        }

        args
    }

    fn follow_args(
        &self,
        filter: &LogFilter,
        cursor: Option<&str>,
        started_at: Timestamp,
    ) -> Vec<String> {
        let mut args = self.command_args(filter, true);
        if let Some(cursor) = cursor {
            args.push(format!("--after-cursor={cursor}"));
        } else {
            args.push(format!(
                "--since={}",
                started_at.strftime("%Y-%m-%d %H:%M:%S%.6f UTC")
            ));
        }
        args
    }

    async fn read_entries(&self, filter: &LogFilter) -> LogResult<Vec<LogEntry>> {
        let (entries, _) = self.read_entries_with_cursor(filter, false).await?;
        Ok(entries)
    }

    async fn read_entries_with_cursor(
        &self,
        filter: &LogFilter,
        capture_cursor: bool,
    ) -> LogResult<(Vec<LogEntry>, Option<String>)> {
        let mut child = Command::new("journalctl")
            .args(self.command_args(filter, false))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| LogError::Internal(format!("failed to start journalctl: {error}")))?;
        let stdout = child.stdout.take().ok_or_else(|| {
            LogError::Internal("journalctl did not provide an output stream".into())
        })?;
        let (entries, reached_limit, cursor) = collect_entries(
            &mut BufReader::new(stdout),
            filter,
            self.max_entries,
            capture_cursor,
        )
        .await?;
        if reached_limit {
            return Ok((entries, cursor));
        }

        let status = child.wait().await.map_err(|error| {
            LogError::Internal(format!("failed to wait for journalctl: {error}"))
        })?;
        if !status.success() {
            return Err(LogError::Internal(format!(
                "journalctl exited with status {status:?}"
            )));
        }
        Ok((entries, cursor))
    }

    fn live_stream(
        &self,
        filter: LogFilter,
        cursor: Option<&str>,
        started_at: Timestamp,
    ) -> LogResult<LogStream> {
        let mut child = Command::new("journalctl")
            .args(self.follow_args(&filter, cursor, started_at))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| LogError::Internal(format!("failed to start journalctl: {error}")))?;
        let stdout = child.stdout.take().ok_or_else(|| {
            LogError::Internal("journalctl did not provide an output stream".into())
        })?;
        let lines = BufReader::new(stdout);

        let entries = stream::unfold(Some((child, lines, filter)), |state| async move {
            let (mut child, mut lines, filter) = state?;
            loop {
                match read_entry(&mut lines).await {
                    Ok(Some(line)) => match parse_entry_line(&line) {
                        Ok(Some(entry)) if matches_filter(&entry, &filter) => {
                            return Some((Ok(entry), Some((child, lines, filter))));
                        }
                        Ok(_) => {}
                        Err(error) => {
                            return Some((Err(error), Some((child, lines, filter))));
                        }
                    },
                    Ok(None) => {
                        return match child.wait().await {
                            Ok(status) if status.success() => None,
                            Ok(status) => Some((
                                Err(LogError::Internal(format!(
                                    "journalctl exited with status {status:?}"
                                ))),
                                None,
                            )),
                            Err(error) => Some((
                                Err(LogError::Internal(format!(
                                    "failed to wait for journalctl: {error}"
                                ))),
                                None,
                            )),
                        };
                    }
                    Err(error) => {
                        return Some((Err(error), None));
                    }
                }
            }
        });

        Ok(Box::pin(entries))
    }
}

async fn read_entry<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> LogResult<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let read = reader
        .take((MAX_ENTRY_BYTES + 1) as u64)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|error| {
            LogError::Internal(format!("failed to read journalctl output: {error}"))
        })?;
    if read == 0 {
        return Ok(None);
    }
    if line.len() > MAX_ENTRY_BYTES || !line.ends_with(b"\n") {
        return Err(LogError::Internal(
            "journalctl entry exceeded the byte limit or was incomplete".into(),
        ));
    }
    Ok(Some(line))
}

async fn collect_entries<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    filter: &LogFilter,
    max_entries: usize,
    capture_cursor: bool,
) -> LogResult<(Vec<LogEntry>, bool, Option<String>)> {
    let mut entries = Vec::new();
    let mut total_bytes = 0usize;
    let mut cursor = None;
    while let Some(line) = read_entry(reader).await? {
        if capture_cursor && cursor.is_none() {
            cursor = Some(
                serde_json::from_slice::<Value>(&line)
                    .map_err(|error| {
                        LogError::Internal(format!("invalid journalctl JSON entry: {error}"))
                    })?
                    .get("__CURSOR")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        LogError::Internal("journalctl entry has no valid cursor".into())
                    })?
                    .to_owned(),
            );
        }
        total_bytes = total_bytes.checked_add(line.len()).ok_or_else(|| {
            LogError::Internal("journalctl snapshot exceeded the byte limit".into())
        })?;
        if total_bytes > MAX_SNAPSHOT_BYTES {
            return Err(LogError::Internal(
                "journalctl snapshot exceeded the byte limit".into(),
            ));
        }
        if let Some(entry) = parse_entry_line(&line)?
            && matches_filter(&entry, filter)
        {
            entries.push(entry);
            if entries.len() == max_entries {
                entries.reverse();
                return Ok((entries, true, cursor));
            }
        }
    }
    entries.reverse();
    Ok((entries, false, cursor))
}

#[async_trait]
impl LogProvider for JournalctlLogProvider {
    async fn entries(&self, filter: LogFilter) -> LogResult<Vec<LogEntry>> {
        self.read_entries(&filter).await
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn stream(&self, filter: LogFilter) -> LogResult<LogStream> {
        if filter.created_before.is_some() {
            return Ok(Box::pin(stream::iter(
                self.read_entries(&filter).await?.into_iter().map(Ok),
            )));
        }

        let started_at = Timestamp::now();
        let (initial, cursor) = self.read_entries_with_cursor(&filter, true).await?;
        let following = self.live_stream(filter, cursor.as_deref(), started_at)?;
        Ok(Box::pin(
            stream::iter(initial.into_iter().map(Ok)).chain(following),
        ))
    }

    async fn configuration(&self) -> LogResult<Vec<LogConfiguration>> {
        Ok(Vec::new())
    }

    async fn configure(&self, _configuration: Vec<LogConfiguration>) -> LogResult<()> {
        Err(LogError::NotSupported(
            "journalctl log configuration is read-only".into(),
        ))
    }

    async fn reset_configuration(&self) -> LogResult<()> {
        Err(LogError::NotSupported(
            "journalctl log configuration is read-only".into(),
        ))
    }
}

fn parse_entry_line(line: &[u8]) -> LogResult<Option<LogEntry>> {
    let value: Value = serde_json::from_slice(line)
        .map_err(|error| LogError::Internal(format!("invalid journalctl JSON entry: {error}")))?;
    let fields = value
        .as_object()
        .ok_or_else(|| LogError::Internal("journalctl entry is not a JSON object".into()))?;

    let Some(msg) = parse_message(fields.get("MESSAGE"))? else {
        return Ok(None);
    };
    let timestamp_micros = fields
        .get("__REALTIME_TIMESTAMP")
        .and_then(field_as_string)
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or_else(|| LogError::Internal("journalctl entry has no valid timestamp".into()))?;
    let timestamp = Timestamp::from_microsecond(timestamp_micros)
        .map_err(|error| LogError::Internal(format!("journalctl timestamp is invalid: {error}")))?;
    let priority = fields.get("PRIORITY").and_then(parse_priority).unwrap_or(6);

    let mut attributes = Map::new();
    for (field, name) in [
        ("_HOSTNAME", "hostname"),
        ("_SYSTEMD_UNIT", "unit"),
        ("SYSLOG_IDENTIFIER", "identifier"),
        ("_COMM", "process"),
        ("_PID", "pid"),
        ("SYSLOG_FACILITY", "facility"),
        ("PRIORITY", "priority"),
    ] {
        if let Some(value) = fields.get(field) {
            attributes.insert(name.into(), value.clone());
        }
    }

    Ok(Some(LogEntry {
        timestamp,
        context: LogContext {
            context_type: "x-sovd-systemd-journal".into(),
            attributes,
        },
        severity: severity(priority),
        msg,
        href: None,
    }))
}

fn parse_message(message: Option<&Value>) -> LogResult<Option<String>> {
    match message {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(message)) => Ok(Some(message.clone())),
        Some(Value::Array(values)) if values.iter().all(Value::is_number) => {
            Ok(Some(decode_message_bytes(values)?))
        }
        Some(Value::Array(values)) => {
            let messages: Vec<String> = values
                .iter()
                .filter_map(|value| match value {
                    Value::Null => None,
                    Value::String(message) => Some(Ok(message.clone())),
                    Value::Array(bytes) => Some(decode_message_bytes(bytes)),
                    _ => Some(Err(LogError::Internal(
                        "journalctl entry has an unsupported message value".into(),
                    ))),
                })
                .collect::<LogResult<_>>()?;
            Ok((!messages.is_empty()).then(|| messages.join("\n")))
        }
        Some(_) => Err(LogError::Internal(
            "journalctl entry has an unsupported message type".into(),
        )),
    }
}

fn decode_message_bytes(values: &[Value]) -> LogResult<String> {
    let bytes: Vec<u8> = values
        .iter()
        .map(|value| {
            value
                .as_u64()
                .and_then(|byte| u8::try_from(byte).ok())
                .ok_or_else(|| {
                    LogError::Internal("journalctl entry has invalid message bytes".into())
                })
        })
        .collect::<LogResult<_>>()?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn parse_priority(value: &Value) -> Option<u8> {
    let priority = match value {
        Value::Array(values) if values.iter().all(Value::is_number) => {
            let bytes = values
                .iter()
                .map(|value| value.as_u64().and_then(|value| u8::try_from(value).ok()))
                .collect::<Option<Vec<_>>>()?;
            std::str::from_utf8(&bytes).ok()?.parse::<u8>().ok()
        }
        Value::Array(values) => values.iter().filter_map(parse_priority).min(),
        value => field_as_string(value).and_then(|value| value.parse::<u8>().ok()),
    };
    priority.filter(|priority| *priority <= 7)
}

fn field_as_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|number| number.to_string()))
}

fn severity(priority: u8) -> LogSeverity {
    match priority {
        0..=2 => LogSeverity::Fatal,
        3 => LogSeverity::Error,
        4 => LogSeverity::Warn,
        5..=6 => LogSeverity::Info,
        _ => LogSeverity::Debug,
    }
}

fn matches_filter(entry: &LogEntry, filter: &LogFilter) -> bool {
    filter
        .severity
        .is_none_or(|threshold| entry.severity.rank() <= threshold.rank())
        && filter
            .created_after
            .is_none_or(|after| entry.timestamp > after)
        && filter
            .created_before
            .is_none_or(|before| entry.timestamp < before)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_journal_entries_and_maps_syslog_severity() {
        let entry = parse_entry_line(
            br#"{"__REALTIME_TIMESTAMP":"1794506400123456","MESSAGE":"service ready","PRIORITY":"3","_HOSTNAME":"ecu-1","_SYSTEMD_UNIT":"APP01.service","SYSLOG_IDENTIFIER":"app01","_COMM":"app01","_PID":"42"}"#,
        )
        .unwrap()
        .unwrap();

        assert_eq!(entry.timestamp.as_microsecond(), 1_794_506_400_123_456);
        assert_eq!(entry.msg, "service ready");
        assert_eq!(entry.severity, LogSeverity::Error);
        assert_eq!(entry.context.context_type, "x-sovd-systemd-journal");
        assert_eq!(
            entry.context.attributes.get("unit"),
            Some(&Value::String("APP01.service".into()))
        );
    }

    #[test]
    fn snapshot_queries_recent_entries_without_excluding_missing_priorities() {
        let provider = JournalctlLogProvider::new("APP01.service").unwrap();
        let args = provider.command_args(
            &LogFilter {
                severity: Some(LogSeverity::Warn),
                ..LogFilter::default()
            },
            false,
        );

        assert!(!args.iter().any(|arg| arg.starts_with("--priority=")));
        assert!(!args.iter().any(|arg| arg.starts_with("--lines=")));
        assert!(args.contains(&"--reverse".to_owned()));
        assert!(args.contains(&"--no-tail".to_owned()));
        assert!(args.contains(&format!("--output-fields={OUTPUT_FIELDS}")));
        assert!(args.contains(&"--unit=APP01.service".to_owned()));
    }

    #[test]
    fn system_journal_is_not_limited_to_a_unit() {
        let args = JournalctlLogProvider::system().command_args(&LogFilter::default(), false);
        assert!(!args.iter().any(|arg| arg.starts_with("--unit=")));
    }

    #[tokio::test]
    async fn time_filters_use_journalctl_timestamps_and_exclusive_bounds() {
        let after: Timestamp = "2026-10-07T09:00:00.123456Z".parse().unwrap();
        let before: Timestamp = "2026-10-07T10:00:00.654321Z".parse().unwrap();
        let filter = LogFilter {
            created_after: Some(after),
            created_before: Some(before),
            ..LogFilter::default()
        };
        let args = JournalctlLogProvider::system().command_args(&filter, false);
        assert!(args.contains(&"--since=2026-10-07 09:00:00.123456 UTC".to_owned()));
        assert!(args.contains(&"--until=2026-10-07 10:00:00.654321 UTC".to_owned()));

        let output = format!(
            "{{\"__REALTIME_TIMESTAMP\":\"{}\",\"MESSAGE\":\"boundary\"}}\n\
             {{\"__REALTIME_TIMESTAMP\":\"{}\",\"MESSAGE\":\"inside\"}}\n\
             {{\"__REALTIME_TIMESTAMP\":\"{}\",\"MESSAGE\":\"boundary\"}}\n",
            after.as_microsecond(),
            after.as_microsecond().checked_add(1).unwrap(),
            before.as_microsecond()
        );
        let (entries, _, _) =
            collect_entries(&mut BufReader::new(output.as_bytes()), &filter, 5, false)
                .await
                .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].msg, "inside");
    }

    #[tokio::test]
    async fn snapshot_returns_last_matching_entries_in_chronological_order() {
        let filter = LogFilter {
            severity: Some(LogSeverity::Info),
            ..LogFilter::default()
        };
        let args = JournalctlLogProvider::system().command_args(&filter, true);
        assert!(!args.iter().any(|arg| arg.starts_with("--priority=")));
        let output = b"{\"__CURSOR\":\"latest\",\"__REALTIME_TIMESTAMP\":\"1794506400000004\",\"MESSAGE\":\"newest\"}\n\
{\"__REALTIME_TIMESTAMP\":\"1794506400000003\",\"MESSAGE\":\"filtered\",\"PRIORITY\":\"7\"}\n\
{\"__REALTIME_TIMESTAMP\":\"1794506400000002\",\"MESSAGE\":\"older\",\"PRIORITY\":[\"4\",\"3\"]}\n\
{\"__REALTIME_TIMESTAMP\":\"1794506400000001\",\"MESSAGE\":\"oldest\"}\n";
        let (entries, reached_limit, cursor) =
            collect_entries(&mut BufReader::new(output.as_slice()), &filter, 2, true)
                .await
                .unwrap();
        assert!(reached_limit);
        assert_eq!(cursor.as_deref(), Some("latest"));
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.msg.as_str())
                .collect::<Vec<_>>(),
            ["older", "newest"]
        );
        assert_eq!(entries[0].severity, LogSeverity::Error);
    }

    #[tokio::test]
    async fn stream_cursor_tracks_newest_entry_even_when_it_does_not_match() {
        let output = b"{\"__CURSOR\":\"newest\",\"__REALTIME_TIMESTAMP\":\"1794506400000002\",\"MESSAGE\":\"debug\",\"PRIORITY\":\"7\"}\n\
{\"__CURSOR\":\"older\",\"__REALTIME_TIMESTAMP\":\"1794506400000001\",\"MESSAGE\":\"error\",\"PRIORITY\":\"3\"}\n";
        let filter = LogFilter {
            severity: Some(LogSeverity::Error),
            ..LogFilter::default()
        };
        let (entries, reached_limit, cursor) =
            collect_entries(&mut BufReader::new(output.as_slice()), &filter, 1, true)
                .await
                .unwrap();
        assert!(reached_limit);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].msg, "error");
        assert_eq!(cursor.as_deref(), Some("newest"));
    }

    #[test]
    fn live_stream_resumes_from_snapshot_cursor_or_start_time() {
        let provider = JournalctlLogProvider::new("APP01.service")
            .unwrap()
            .with_max_entries(17)
            .unwrap();
        let started_at: Timestamp = "2026-10-07T09:00:00Z".parse().unwrap();
        let args = provider.follow_args(&LogFilter::default(), Some("latest"), started_at);
        assert!(args.contains(&"--after-cursor=latest".to_owned()));
        assert!(!args.iter().any(|arg| arg.starts_with("--lines=")));
        assert!(args.contains(&"--no-tail".to_owned()));
        assert!(args.contains(&"--follow".to_owned()));
        let args = provider.follow_args(&LogFilter::default(), None, started_at);
        assert!(args.contains(&"--since=2026-10-07 09:00:00.000000 UTC".to_owned()));
        assert!(!args.iter().any(|arg| arg.starts_with("--after-cursor=")));
    }

    #[test]
    fn unit_is_passed_as_a_single_argument() {
        let provider = JournalctlLogProvider::new("app;touch /tmp/not-run").unwrap();
        let args = provider.command_args(&LogFilter::default(), false);

        assert!(args.contains(&"--unit=app;touch /tmp/not-run".to_owned()));
        assert_eq!(args.len(), 7);
    }

    #[test]
    fn parses_numeric_journal_fields() {
        let entry = parse_entry_line(
            br#"{"__REALTIME_TIMESTAMP":1794506400000000,"MESSAGE":"debug","PRIORITY":7,"_PID":42}"#,
        )
        .unwrap()
        .unwrap();

        assert_eq!(entry.severity, LogSeverity::Debug);
        assert_eq!(
            entry.context.attributes.get("pid"),
            Some(&Value::Number(42.into()))
        );
    }

    #[test]
    fn decodes_binary_and_repeated_journal_messages() {
        let binary = parse_entry_line(
            br#"{"__REALTIME_TIMESTAMP":"1794506400000000","MESSAGE":[104,105,10,255]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(binary.msg, "hi\n\u{fffd}");

        let repeated = parse_entry_line(
            br#"{"__REALTIME_TIMESTAMP":"1794506400000000","MESSAGE":["first","second"]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(repeated.msg, "first\nsecond");
    }

    #[tokio::test]
    async fn skips_entries_without_a_message_but_rejects_malformed_message_bytes() {
        let output = br#"{"__REALTIME_TIMESTAMP":"1794506400000000","MESSAGE":null}
{"__REALTIME_TIMESTAMP":"1794506400000000"}
{"__REALTIME_TIMESTAMP":"1794506400000000","MESSAGE":"visible"}
"#;
        let (entries, _, _) = collect_entries(
            &mut BufReader::new(output.as_slice()),
            &LogFilter::default(),
            5,
            false,
        )
        .await
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].msg, "visible");

        assert!(
            parse_entry_line(br#"{"__REALTIME_TIMESTAMP":"1794506400000000","MESSAGE":[256]}"#,)
                .is_err()
        );
    }

    #[test]
    fn handles_mixed_repeated_messages_and_invalid_priorities() {
        let entry = parse_entry_line(
            br#"{"__REALTIME_TIMESTAMP":"1794506400000000","MESSAGE":["first",null,[104,105,255]],"PRIORITY":["wrong","4","3"]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(entry.msg, "first\nhi\u{fffd}");
        assert_eq!(entry.severity, LogSeverity::Error);
        let entry = parse_entry_line(
            br#"{"__REALTIME_TIMESTAMP":"1794506400000000","MESSAGE":"fallback","PRIORITY":"unknown"}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(entry.severity, LogSeverity::Info);
        let entry = parse_entry_line(
            br#"{"__REALTIME_TIMESTAMP":"1794506400000000","MESSAGE":"binary priority","PRIORITY":[[52],"3"]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(entry.severity, LogSeverity::Error);
    }

    #[tokio::test]
    async fn bounds_entry_and_total_snapshot_bytes() {
        let oversized = format!("{{\"MESSAGE\":\"{}\"}}\n", "x".repeat(MAX_ENTRY_BYTES));
        assert!(
            collect_entries(
                &mut BufReader::new(oversized.as_bytes()),
                &LogFilter::default(),
                1,
                false,
            )
            .await
            .is_err()
        );

        let entry = format!(
            "{{\"__REALTIME_TIMESTAMP\":\"1794506400000000\",\"MESSAGE\":\"{}\"}}\n",
            "x".repeat(32_000)
        );
        let output = entry.repeat(MAX_SNAPSHOT_BYTES / entry.len() + 1);
        assert!(
            collect_entries(
                &mut BufReader::new(output.as_bytes()),
                &LogFilter {
                    severity: Some(LogSeverity::Fatal),
                    ..LogFilter::default()
                },
                1,
                false,
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn rejects_empty_units_and_zero_entry_limits() {
        assert!(JournalctlLogProvider::new("").is_err());
        assert!(
            JournalctlLogProvider::new("service.service")
                .unwrap()
                .with_max_entries(0)
                .is_err()
        );
    }

    #[tokio::test]
    async fn provider_does_not_claim_to_configure_the_journal() {
        let provider = JournalctlLogProvider::new("service.service").unwrap();
        assert_eq!(provider.configuration().await.unwrap(), Vec::new());
        assert!(matches!(
            provider.configure(Vec::new()).await,
            Err(LogError::NotSupported(_))
        ));
        assert!(matches!(
            provider.reset_configuration().await,
            Err(LogError::NotSupported(_))
        ));
    }
}
