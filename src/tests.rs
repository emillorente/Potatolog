use std::path::PathBuf;

use crate::filters::{Condition, Expression, Operation, Pattern, View};
use crate::process;
use crate::readers::LogFile;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn get_view() -> View {
    View {
        operations: vec![
            // If: has timestamp
            Operation::If {
                condition: Condition::Match {
                    expression: Expression::Record,
                    pattern: Pattern::new("^(?P<time>[0-9TZ:-]+) (?P<message>.*)$".to_owned()),
                },
                // Hash timestamp, then
                then_ops: vec![
                    // If, message is HTTP access
                    Operation::If {
                        condition: Condition::Match {
                            expression: Expression::Var("message".to_owned()),
                            pattern: Pattern::new(
                                "^(?P<client>[0-9]+(\\.[0-9]+){3}) ([^ ]+ ){2}\\[.+\\] \"(?P<vhost>[^\"]+)\""
                                    .to_owned(),
                            ),
                        },
                        // HTTP access, then
                        then_ops: vec![Operation::Set {
                            target: "service".to_owned(),
                            expression: Expression::Constant("frontend".to_owned()),
                        }],
                        // HTTP access, else
                        else_ops: vec![
                            // If, message has service name
                            Operation::If {
                                condition: Condition::Match {
                                    expression: Expression::Var("message".to_owned()),
                                    pattern: Pattern::new(
                                        "^service=(?P<service>[^ ]+) (?P<message>.*)$".to_owned(),
                                    ),
                                },
                                then_ops: vec![],
                                else_ops: vec![],
                            },
                        ],
                    },
                    Operation::ColorBy(Expression::Var("service".to_owned())),
                ],
                // Has timestamp, else
                else_ops: vec![Operation::Set {
                    target: "time".to_owned(),
                    expression: Expression::LastVarValue("time".to_owned()),
                }],
            },
            // If: is error
            Operation::If {
                condition: Condition::Match {
                    expression: Expression::Record,
                    pattern: Pattern::new("\\bERROR\\b".to_owned()),
                },
                // Is error, then
                then_ops: vec![Operation::Set {
                    target: "error".to_owned(),
                    expression: Expression::Constant("".to_owned()),
                }],
                // Is error, else
                else_ops: vec![Operation::If {
                    condition: Condition::Match {
                        expression: Expression::Record,
                        pattern: Pattern::new("\\bDEBUG\\b".to_owned()),
                    },
                    then_ops: vec![Operation::SkipRecord],
                    else_ops: vec![],
                }],
            },
        ],
    }
}

#[test]
fn test_serialize() {
    let view = get_view();
    let mut buf = Vec::new();
    serde_json::to_writer_pretty(&mut buf, &view).expect("Error serializing");
    let value: serde_json::Value =
        serde_json::from_slice(&buf).expect("Serialized view is valid JSON");
    assert_eq!(value["operations"].as_array().map(Vec::len), Some(2));
}

#[test]
fn test_print() {
    let view = get_view();
    let rendered = format!("{view:?}");
    assert!(rendered.contains("Match"));
    assert!(rendered.contains("SkipRecord"));
    assert!(rendered.contains("LastVarValue"));
}

#[test]
fn test_process() {
    let file = LogFile::open(fixture("process_synthetic.txt"))
        .expect("Can't open synthetic process fixture");
    let view = get_view();
    let records: Vec<_> = process(Box::new(file), view)
        .collect::<Result<Vec<_>, _>>()
        .expect("Error during processing");

    // 6 physical lines: one DEBUG line is skipped by the view.
    assert_eq!(records.len(), 5);
    assert_eq!(
        records[0].get("time"),
        Some("2024-01-01T10:00:00"),
        "timestamp captured for first line"
    );
    assert_eq!(records[0].get("service"), Some("frontend"));
    assert_eq!(records[0].get("client"), Some("127.0.0.1"));
    assert_eq!(records[1].get("service"), Some("payments"));
    assert_eq!(records[1].get("error"), Some(""));
    assert!(
        records[2].text.contains("café ñ 日本語 🚀"),
        "Unicode message preserved"
    );
    assert_eq!(
        records[3].get("time"),
        Some("2024-01-01T10:00:03"),
        "continuation reuses last timestamp"
    );
    assert_eq!(records[4].get("time"), Some("2024-01-01T10:00:03"));
}
