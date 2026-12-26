use std::io::Error as IoError;
use std::path::Path;

use potatolog::filters::View;
use potatolog::readers::{LogCoreReader, LogFile, LogQueryReader, LogReader, detect_reader};
use potatolog::{Record, process};

mod support;

fn fixture(name: &str) -> std::path::PathBuf {
    support::fixture(name)
}

fn view_from(name: &str) -> View {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(name))
        .expect("read bundled view");
    serde_json::from_str(&text).expect("parse bundled view")
}

fn read_all(mut reader: Box<dyn potatolog::readers::LogReader>) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(record) = reader.read_record().expect("read record") {
        out.push(record);
    }
    out
}

fn processed(path: &std::path::Path, view_name: &str) -> Vec<Record> {
    let reader = detect_reader(path).expect("detect reader");
    let view = view_from(view_name);
    process(reader, view)
        .collect::<Result<Vec<_>, IoError>>()
        .expect("process fixture")
}

#[test]
fn plain_reader_handles_unicode_crlf_blank_long_and_eof_without_newline() {
    let path = fixture("plain_synthetic.txt");
    let mut reader = LogFile::open(&path).expect("open plain synthetic fixture");
    let mut records = Vec::new();
    while let Some(r) = reader.read_record().expect("read plain record") {
        records.push(r);
    }
    assert_eq!(records.len(), 6);
    assert!(records[0].starts_with("2024/01/02 10:00:00 INFO alpha"));
    assert!(records[1].contains("üñîçødé café 日本語 🚀"));
    assert_eq!(records[2], "");
    assert_eq!(records[3], "2024/01/02 10:00:02 WARN gamma CRLF");
    assert!(!records[3].contains('\r'));
    assert!(records[4].len() > 32_000);
    assert!(records[4].ends_with("tail Ω"));
    assert_eq!(
        records[5],
        "2024/01/02 10:00:04 INFO last line without newline"
    );

    // Detect picks the line reader for plain text and seek/tell is consistent.
    let mut detected = detect_reader(&path).expect("detect plain");
    assert_eq!(
        detected.read_record().unwrap().as_deref(),
        Some(records[0].as_str())
    );
    let offset = detected.tell();
    assert!(offset > 0);
    detected.seek(0).expect("seek to start");
    assert_eq!(detected.tell(), 0);
    assert_eq!(
        detected.read_record().unwrap().as_deref(),
        Some(records[0].as_str())
    );
}

#[test]
fn core_reader_handles_multiline_unicode_large_and_malformed_records() {
    let path = fixture("core_synthetic.out");
    let records = read_all(Box::new(
        LogCoreReader::open(&path).expect("open core synthetic"),
    ));
    assert_eq!(records.len(), 10);
    assert!(records[0].ends_with("~@_~"));
    assert!(records[1].contains("café ñ 日本語 🚀"));
    assert!(
        records[2].contains("<note lang=\"es\">multiline\nxml text</note>"),
        "CORE record spans physical lines"
    );
    assert!(records[7].len() > 40_000);
    assert!(records[7].ends_with("Ω~src_big~~50~srcC_big~51~@_~"));
    assert!(
        records[8].contains("extra~tilde in message"),
        "malformed extra tilde preserved"
    );
    assert!(
        !records[9].ends_with("~@_~"),
        "incomplete record has no delimiter"
    );
    assert!(records[9].contains("incomplete record without delimiter"));

    let detected = read_all(detect_reader(&path).expect("detect core"));
    assert_eq!(detected, records, "detect_reader selects CORE reader");

    let parsed = processed(&path, "view_core.json");
    assert_eq!(parsed.len(), 10, "all records are emitted, parsed or not");
    assert_eq!(
        parsed
            .iter()
            .filter(|r| r.get("component").is_some())
            .count(),
        8,
        "malformed and delimiter-less records are not parsed into fields"
    );
    assert_eq!(parsed[1].get("user"), Some("bob"));
    assert_eq!(
        parsed[1].get("message"),
        Some("Unicode message café ñ 日本語 🚀")
    );
    assert_eq!(parsed[2].get("component"), Some("billingSvc"));
    assert_eq!(parsed[3].get("component"), Some("TRIGGER"));
    assert_eq!(
        parsed[5].get("timestamp"),
        Some(""),
        "empty timestamp kept as empty string"
    );
    assert_eq!(
        parsed[7].get("message"),
        Some(format!("BIG:{}Ω", "A".repeat(40_960)).as_str())
    );
}

#[test]
fn reu_reader_handles_unicode_multiline_prefixes_and_incomplete_tail() {
    let path = fixture("reu_synthetic.out");
    let records = read_all(Box::new(
        LogQueryReader::open(&path).expect("open reu synthetic"),
    ));
    assert_eq!(records.len(), 4);
    assert!(records[0].contains("CONTEXT@INFO,compA"));
    assert!(records[0].contains("SELECT * FROM users WHERE name = 'café'"));
    assert!(records[1].contains("UPDATE accounts SET note = '日本語'"));
    assert!(records[2].contains("INSERT INTO logs VALUES ('Ω')"));
    assert!(
        records[3].starts_with("/*** Query (40ms)") && records[3].ends_with('~'),
        "incomplete trailing header has empty SQL"
    );

    let detected = read_all(detect_reader(&path).expect("detect reu"));
    assert_eq!(detected, records, "detect_reader selects REU reader");

    let parsed = processed(&path, "view_reu.json");
    assert_eq!(parsed.len(), 4);
    assert_eq!(parsed[0].get("level"), Some("INFO"));
    assert_eq!(parsed[0].get("component"), Some("compA"));
    assert_eq!(parsed[0].get("timestamp"), Some("25/07/26 10:00:00"));
    assert_eq!(
        parsed[0].get("message"),
        Some("SELECT * FROM users WHERE name = 'café'")
    );
    assert_eq!(
        parsed[2].get("message"),
        Some("INSERT INTO logs VALUES ('Ω')")
    );
    assert_eq!(parsed[3].get("message"), Some(""));
}

#[test]
fn reu_detect_fixture_handles_pipe_context_and_incomplete_tail() {
    let path = fixture("reu_detect_synthetic.out");
    let records = read_all(detect_reader(&path).expect("detect reu pipe fixture"));
    assert_eq!(records.len(), 3);
    assert!(records[0].contains("SELECT * FROM users"));
    assert!(records[1].contains("INSERT INTO logs"));
    assert!(records[2].contains("CONTEXT@300ms|WARN"));
}
