use crate::app::LogEntry;
use crate::parser::{DltMessage, TimestampDomain};
use crate::ui::format_message_timestamp;
use std::collections::BinaryHeap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;

const WINDOW_US: u64 = 30_000_000;
const MAX_ENTRIES: usize = 500;
const MAX_PAYLOAD_BYTES: usize = 2048;

pub(crate) struct Investigation {
    pub anchor: usize,
    pub indices: Vec<usize>,
    in_window: usize,
    incomparable: usize,
}

fn comparable_time(anchor: &LogEntry, entry: &LogEntry) -> Option<u64> {
    match (
        anchor.message.timestamp_domain,
        entry.message.timestamp_domain,
    ) {
        (TimestampDomain::StorageAbsolute, TimestampDomain::StorageAbsolute) => {
            Some(entry.message.timestamp_us)
        }
        (TimestampDomain::DaemonRelative, TimestampDomain::DaemonRelative)
            if anchor.source_index == entry.source_index
                && anchor.message.ecu_id == entry.message.ecu_id
                && anchor.daemon_epoch == entry.daemon_epoch
                && anchor.daemon_wrap_offset == entry.daemon_wrap_offset =>
        {
            // A backward jump classified as a wrap could also be a restart.
            Some(entry.message.timestamp_us)
        }
        _ => None,
    }
}

impl Investigation {
    pub fn select(logs: &[LogEntry], anchor: usize) -> Option<Self> {
        let selected = logs.get(anchor)?;
        selected.source_file.as_ref()?;
        let center = comparable_time(selected, selected)?;
        let mut nearest = BinaryHeap::new();
        let mut in_window = 0;
        let mut incomparable = 0;
        for (index, entry) in logs.iter().enumerate() {
            let Some(time) = comparable_time(selected, entry) else {
                incomparable += 1;
                continue;
            };
            let distance = time.abs_diff(center);
            if distance <= WINDOW_US {
                in_window += 1;
                // Keep the anchor even when many entries share its timestamp.
                nearest.push((distance, index != anchor, index));
                if nearest.len() > MAX_ENTRIES {
                    nearest.pop();
                }
            }
        }
        let mut indices: Vec<_> = nearest.into_iter().map(|(_, _, index)| index).collect();
        indices.sort_unstable_by_key(|&index| (comparable_time(selected, &logs[index]), index));
        Some(Self {
            anchor,
            indices,
            in_window,
            incomparable,
        })
    }
}

pub struct TextWriter {
    file: BufWriter<File>,
}

impl TextWriter {
    pub fn create_new(path: &Path) -> io::Result<Self> {
        Self::create_with_header(path, |file| {
            writeln!(file, "Timestamp, ECU, APP, CTX, Level, Payload")
        })
    }

    fn create_with_header(
        path: &Path,
        header: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
    ) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let mut writer = Self {
            file: BufWriter::new(file),
        };
        if let Err(error) = header(&mut writer.file) {
            drop(writer);
            let _ = std::fs::remove_file(path);
            return Err(error);
        }
        Ok(writer)
    }

    pub(crate) fn create_investigation(
        path: &Path,
        report: &Investigation,
        anchor: &LogEntry,
        file_errors: usize,
        skipped_bytes: usize,
    ) -> io::Result<Self> {
        Self::create_with_header(path, |file| {
            writeln!(file, "DLT investigation")?;
            writeln!(
                file,
                "Anchor: source={} message={}",
                anchor.source_index + 1,
                anchor.source_message_number
            )?;
            writeln!(file, "Window: +/-{} us; view filters ignored", WINDOW_US)?;
            writeln!(
                file,
                "Matches: {}; omitted by {}-entry limit: {}; incomparable timestamps omitted (whole capture): {}",
                report.in_window,
                MAX_ENTRIES,
                report.in_window.saturating_sub(MAX_ENTRIES),
                report.incomparable
            )?;
            writeln!(
                file,
                "Input files with errors: {file_errors}; skipped input bytes: {skipped_bytes}"
            )?;
            writeln!(
                file,
                "References: one-based source and parsed message numbers; file paths are local"
            )?;
            writeln!(
                file,
                "StorageAbsolute uses recorded epoch microseconds; clock synchronization is not verified."
            )?;
            writeln!(
                file,
                "DaemonRelative is comparable only within the same source, ECU and detected epoch."
            )?;
            writeln!(
                file,
                "Entries across inferred wraps are counted as incomparable: a wrap cannot be distinguished from a restart."
            )?;
            writeln!(
                file,
                "Absence from this excerpt does not prove an event did not occur."
            )?;
            writeln!(file)
        })
    }

    pub(crate) fn write_investigation_entry(&mut self, entry: &LogEntry) -> io::Result<()> {
        let log = &entry.message;
        let payload = log.payload_text();
        let mut end = payload.len().min(MAX_PAYLOAD_BYTES);
        while !payload.is_char_boundary(end) {
            end -= 1;
        }
        write!(
            self.file,
            "source={} message={} file={:?} clock={:?} timestamp_us={}",
            entry.source_index + 1,
            entry.source_message_number,
            entry
                .source_file
                .as_deref()
                .map_or_else(|| Path::new("-"), |path| path.as_path()),
            log.timestamp_domain,
            log.timestamp_us
        )?;
        if log.timestamp_domain == TimestampDomain::DaemonRelative {
            write!(
                self.file,
                " epoch={} wrap_offset_us={}",
                entry.daemon_epoch, entry.daemon_wrap_offset
            )?;
        }
        writeln!(
            self.file,
            " ecu={:?} app={:?} ctx={:?} level={:?} payload={:?}{}",
            log.ecu_id,
            log.apid.as_deref().unwrap_or("-"),
            log.ctid.as_deref().unwrap_or("-"),
            log.log_level,
            &payload[..end],
            if end < payload.len() {
                " [payload truncated]"
            } else {
                ""
            }
        )
    }

    pub fn write_message(&mut self, log: &DltMessage) -> io::Result<()> {
        let level_str = match &log.log_level {
            Some(crate::parser::LogLevel::Fatal) => "FTL",
            Some(crate::parser::LogLevel::Error) => "ERR",
            Some(crate::parser::LogLevel::Warn) => "WRN",
            Some(crate::parser::LogLevel::Info) => "INF",
            Some(crate::parser::LogLevel::Debug) => "DBG",
            Some(crate::parser::LogLevel::Verbose) => "VRB",
            Some(crate::parser::LogLevel::Unknown(_)) => "UNK",
            None => "---",
        };

        writeln!(
            self.file,
            "{} [{}] [{}] [{}] [{}] {}",
            format_message_timestamp(log),
            log.ecu_id,
            log.apid.as_deref().unwrap_or("-"),
            log.ctid.as_deref().unwrap_or("-"),
            level_str,
            log.payload_text()
        )
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Exports a slice of DltMessage references to a text file.
pub fn export_to_txt(logs: &[&DltMessage], path: &str) -> io::Result<()> {
    let mut writer = TextWriter::create_new(Path::new(path))?;
    for log in logs {
        writer.write_message(log)?;
    }
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Read};
    use tempfile::tempdir;

    fn entry(source: usize, timestamp_us: u64, domain: TimestampDomain) -> LogEntry {
        let mut message = DltMessage::new(timestamp_us, "ECU1".into(), None, None, None, vec![]);
        message.timestamp_domain = domain;
        LogEntry::new(message, Some("capture.dlt".into()), source)
    }

    #[test]
    fn investigation_relative_window_rejects_incompatible_clocks() {
        use TimestampDomain::{DaemonRelative, Missing, StorageAbsolute};
        let mut logs = [
            entry(0, 0, DaemonRelative),
            entry(0, 100, DaemonRelative),
            entry(0, 200, DaemonRelative),
            entry(0, 200, DaemonRelative),
            entry(1, 100, DaemonRelative),
            entry(0, 100, StorageAbsolute),
            entry(0, 0, Missing),
        ];
        logs[2].daemon_epoch = 1;
        logs[3].message.ecu_id = "ECU2".into();
        let report = Investigation::select(&logs, 1).unwrap();
        assert_eq!(report.indices, [0, 1]);
        assert_eq!(report.incomparable, 5);
        assert!(Investigation::select(&logs, 6).is_none());
    }

    #[test]
    fn investigation_does_not_cross_an_inferred_wrap_in_either_direction() {
        use TimestampDomain::DaemonRelative;
        const WRAP: u64 = (u32::MAX as u64 + 1) * 100;
        let mut logs = [
            entry(0, WRAP - 200, DaemonRelative),
            entry(0, WRAP - 100, DaemonRelative),
            entry(0, 100, DaemonRelative),
            entry(0, 200, DaemonRelative),
        ];
        for entry in &mut logs[2..] {
            entry.daemon_wrap_offset = WRAP;
        }
        for (anchor, expected) in [(1, [0, 1]), (2, [2, 3])] {
            let report = Investigation::select(&logs, anchor).unwrap();
            assert_eq!(report.indices, expected);
            assert_eq!(report.incomparable, 2);
        }
    }

    #[test]
    fn investigation_limit_keeps_anchor_and_nearest_entries() {
        let mut logs: Vec<_> = (0..MAX_ENTRIES + 2)
            .map(|_| entry(0, 100, TimestampDomain::StorageAbsolute))
            .collect();
        logs[0].message.timestamp_us = 101;
        let anchor = logs.len() - 1;
        let report = Investigation::select(&logs, anchor).unwrap();
        assert_eq!(report.in_window, MAX_ENTRIES + 2);
        assert_eq!(report.indices.len(), MAX_ENTRIES);
        assert_eq!(report.indices.last(), Some(&anchor));
        assert!(!report.indices.contains(&0));
    }

    #[test]
    fn test_export_to_txt() {
        let msg = DltMessage::new(
            1_234_567_890,
            "ECU1".to_string(),
            Some("APP1".to_string()),
            Some("CTX1".to_string()),
            Some(crate::parser::LogLevel::Info),
            b"test export message".to_vec(),
        );

        let temp_dir = tempdir().unwrap();
        let export_path = temp_dir.path().join("export.txt");
        let path = export_path.to_str().unwrap();

        let logs = vec![&msg];
        assert!(!msg.payload_text_is_initialized());
        export_to_txt(&logs, path).unwrap();
        assert!(msg.payload_text_is_initialized());

        let mut file = std::fs::File::open(path).unwrap();
        let mut content = String::new();
        file.read_to_string(&mut content).unwrap();

        assert!(content.contains("Timestamp, ECU, APP, CTX, Level, Payload"));
        assert!(content.contains("[ECU1] [APP1] [CTX1] [INF] test export message"));
        assert!(content.contains("00:20:34.567890")); // format_timestamp result
    }

    #[test]
    fn test_export_does_not_overwrite_existing_file() {
        let temp_dir = tempdir().unwrap();
        let export_path = temp_dir.path().join("existing.txt");
        fs::write(&export_path, "keep me").unwrap();

        let error = export_to_txt(&[], export_path.to_str().unwrap()).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(export_path).unwrap(), "keep me");
    }
}
