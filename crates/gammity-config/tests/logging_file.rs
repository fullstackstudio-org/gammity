//! `logging.file`: on by default, `null` turns it off, an object changes it, and old configs stay
//! valid.

#![allow(clippy::unwrap_used)]

use gammity_config::model::{Config, LogFile, LogRotate, Logging};

fn logging(json: &str) -> Logging {
    let c: Config =
        serde_json::from_str(&format!(r#"{{ "version": 1, "logging": {json} }}"#)).unwrap();
    c.logging
}

#[test]
fn an_absent_file_is_the_default_file() {
    for json in ["{}", r#"{ "level": "debug" }"#] {
        let file = logging(json).file.expect("on by default");
        assert_eq!(file.path, "/var/log/gammity/gammity.log");
        assert_eq!(file.rotate, LogRotate::Daily);
        assert_eq!(file.max_age_days, 14);
        assert_eq!(file.max_size_mb, 50);
        assert_eq!(file, LogFile::default());
    }
    let none: Config = serde_json::from_str(r#"{ "version": 1 }"#).unwrap();
    assert_eq!(none.logging.file, Some(LogFile::default()));
}

#[test]
fn null_turns_the_file_off() {
    assert_eq!(logging(r#"{ "file": null }"#).file, None);
}

#[test]
fn explicit_values_are_kept_and_the_rest_defaults() {
    let file = logging(r#"{ "file": { "path": "/tmp/g.log", "rotate": "size", "keep": 3 } }"#)
        .file
        .unwrap();
    assert_eq!(file.path, "/tmp/g.log");
    assert_eq!(file.rotate, LogRotate::Size);
    assert_eq!(file.keep, 3);
    assert_eq!(file.max_size_mb, 50);
    assert_eq!(file.max_age_days, 14);
    // Only the path: the rest is the default (the path used to be required).
    let file = logging(r#"{ "file": { "max_age_days": 30 } }"#)
        .file
        .unwrap();
    assert_eq!(file.path, "/var/log/gammity/gammity.log");
    assert_eq!(file.max_age_days, 30);
}

#[test]
fn an_old_config_with_size_fields_is_still_valid() {
    let file = logging(r#"{ "file": { "path": "/var/log/x.log", "max_size_mb": 10, "keep": 2 } }"#)
        .file
        .unwrap();
    assert_eq!((file.max_size_mb, file.keep), (10, 2));
    assert_eq!(file.rotate, LogRotate::Daily);
}

#[test]
fn writing_the_config_keeps_the_difference_only() {
    let write = |l: &Logging| {
        let c = Config {
            logging: l.clone(),
            ..serde_json::from_str(r#"{ "version": 1 }"#).unwrap()
        };
        serde_json::to_value(&c).unwrap()["logging"].clone()
    };
    // The default is not written, off is written as null, a change as its difference.
    let mut l = Logging::default();
    assert!(write(&l).get("file").is_none());
    l.file = None;
    assert_eq!(write(&l)["file"], serde_json::Value::Null);
    l.file = Some(LogFile {
        rotate: LogRotate::Size,
        ..LogFile::default()
    });
    assert_eq!(write(&l)["file"], serde_json::json!({ "rotate": "size" }));
    // And it reads back the same.
    let back = logging(&write(&l).to_string());
    assert_eq!(back, l);
}

#[test]
fn the_schema_records_the_default_file() {
    let schema = serde_json::to_value(gammity_config::json_schema()).unwrap();
    let text = schema.to_string();
    assert!(text.contains("/var/log/gammity/gammity.log"), "{text}");
    assert!(text.contains("max_age_days"), "{text}");
}
