//! Validation of the Astra parity fields: image inputs, stream pictures, `ui.servers`,
//! `http.cors_origins` and `settings.data_dir`.

#![allow(clippy::unwrap_used)]

use gammity_config::load_str;
use gammity_config::model::{ImageAudioCodec, Input};

/// The error paths of a config text (empty when it is valid).
fn errors(text: &str) -> Vec<String> {
    match load_str(text) {
        Ok(loaded) => loaded
            .warnings
            .iter()
            .filter(|i| i.is_error())
            .map(|i| i.path.clone())
            .collect(),
        Err(e) => e
            .issues()
            .iter()
            .filter(|i| i.is_error())
            .map(|i| i.path.clone())
            .collect(),
    }
}

fn with_input(input: &str) -> String {
    format!(r#"{{ "version": 1, "streams": [ {{ "id": "a", "inputs": [{input}] }} ] }}"#)
}

#[test]
fn image_input_defaults_and_rules() {
    let loaded = load_str(&with_input(
        r#"{ "type": "image", "id": "s", "path": "/x/slate.png" }"#,
    ))
    .unwrap();
    let Input::Image(i) = &loaded.config.streams[0].inputs[0] else {
        panic!("not an image input");
    };
    assert_eq!(
        (i.width, i.height, i.fps, i.video_bitrate_kbps),
        (1280, 720, 25, 300)
    );
    assert!(i.audio);
    assert_eq!(i.audio_codec, ImageAudioCodec::Mp2);
    assert_eq!(loaded.config.streams[0].inputs[0].kind(), "image");

    assert_eq!(
        errors(&with_input(r#"{ "type": "image", "id": "s" }"#)),
        ["streams[0].inputs[0]"]
    );
    assert_eq!(
        errors(&with_input(
            r#"{ "type": "image", "id": "s", "path": "/a.png", "url": "https://h/a.png" }"#
        )),
        ["streams[0].inputs[0]"]
    );
    assert_eq!(
        errors(&with_input(
            r#"{ "type": "image", "id": "s", "url": "ftp://h/a.png" }"#
        )),
        ["streams[0].inputs[0].url"]
    );
    assert_eq!(
        errors(&with_input(
            r#"{ "type": "image", "id": "s", "path": "/a.png", "width": 721, "fps": 0 }"#
        )),
        ["streams[0].inputs[0].width", "streams[0].inputs[0].fps"]
    );
    assert_eq!(
        errors(&with_input(
            r#"{ "type": "image", "id": "s", "path": "/a.png", "text": "two\nlines" }"#
        )),
        ["streams[0].inputs[0].text"]
    );
}

#[test]
fn ui_servers_cors_origins_and_data_dir() {
    let ok = r#"{ "version": 1,
        "settings": { "data_dir": "state" },
        "http": { "cors_origins": ["https://dash.example.net", "http://127.0.0.1:8000"] },
        "ui": { "servers": [
            { "name": "b", "url": "https://b.example.net:8000/", "token": "gmt_x" },
            { "name": "c", "url": "http://10.0.0.3:8000" } ] } }"#;
    assert!(errors(ok).is_empty(), "{:?}", errors(ok));

    let bad = r#"{ "version": 1,
        "settings": { "data_dir": " " },
        "http": { "cors_origins": ["https://dash.example.net/", "*"] },
        "ui": { "servers": [
            { "name": "b", "url": "https://b.example.net/api" },
            { "name": "b", "url": "https://u:p@c.example.net" } ] } }"#;
    assert_eq!(
        errors(bad),
        [
            "ui.servers[0].url",
            "ui.servers[1].name",
            "ui.servers[1].url",
            "http.cors_origins[0]",
            "http.cors_origins[1]",
            "settings.data_dir",
        ]
    );
}

#[test]
fn stream_pictures() {
    let stream = |image: &str| {
        format!(
            r#"{{ "version": 1, "streams": [ {{ "id": "a", "image": {image},
                "inputs": [{{ "type": "file", "id": "f", "path": "/a.ts" }}] }} ] }}"#
        )
    };
    assert!(errors(&stream(r#""https://img.example.net/a.png""#)).is_empty());
    assert!(errors(&stream(r#""images/a.jpg""#)).is_empty());
    assert_eq!(errors(&stream(r#""a.gif""#)), ["streams[0].image"]);
    assert_eq!(errors(&stream(r#""https://""#)), ["streams[0].image"]);
}
