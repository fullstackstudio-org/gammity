//! "Pin defaults" must not change what a transcoder resolves to: its audio is merged field by
//! field from the profile, the transcoder, an `audio_tracks` entry and the rendition (an absent
//! field takes the layer below, not the default). Checked on the resolved transcoders.

#![allow(clippy::unwrap_used)]

use gammity_config::json_schema;
use gammity_config::parse_value;
use gammity_config::pin::{Schema, pin_all};
use serde_json::{Value, json};

fn config() -> Value {
    json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000" }] },
        "transcode_profiles": [{
            "id": "p",
            "audio": { "codec": "mp2", "sample_rate": 44100, "loudness": { "target_lufs": -16.0 } },
            "renditions": [{ "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "bitrate_kbps": 2000 } }],
        }],
        "transcoders": [
            {
                "id": "t1", "source": "s", "profile": "p",
                "audio": { "bitrate_kbps": 192, "loudness": { "true_peak_db": -2.0 } },
                "audio_tracks": [{ "language": "eng", "audio": { "codec": "aac" } }],
                "renditions": [{
                    "id": "r1",
                    "video": { "codec": "h264", "width": 1280, "height": 720, "bitrate_kbps": 2000 },
                    "audio": { "codec": "aac", "sample_rate": 48000 },
                }],
            },
            {
                "id": "t2", "source": "s",
                "audio": { "codec": "aac" },
                "renditions": [
                    { "id": "a", "video": "copy", "audio": { "channels": 2 } },
                    { "id": "b", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 800 } },
                ],
            },
            { "id": "t3", "source": "s", "profile": "p" },
        ],
        "streams": [{
            "id": "s",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }],
        }],
    })
}

#[test]
fn pinning_keeps_the_resolved_transcoders_with_profiles_audio_tracks_and_renditions() {
    let c = config();
    let before = parse_value(&c).unwrap();
    let mut pinned = c;
    let written = pin_all(
        &Schema {
            root: json_schema(),
        },
        &mut pinned,
    );
    let after = parse_value(&pinned).unwrap();
    // The pin did write, also into the transcoders (the ones without a profile take defaults)...
    assert!(
        written.iter().any(|p| p.starts_with("transcoders[1].")),
        "{written:?}"
    );
    // ...but nothing in a layer that is merged field by field.
    for p in &written {
        assert!(
            !p.contains(".audio.") && !p.contains(".audio_tracks"),
            "{p} is written into merged audio"
        );
    }
    // Every transcoder that has a profile keeps the settings it takes from it.
    for (b, a) in before.transcoders.iter().zip(&after.transcoders) {
        let rb = gammity_transcode::resolve(&before, b).unwrap();
        let ra = gammity_transcode::resolve(&after, a).unwrap();
        assert_eq!(rb, ra, "resolved transcoder {}", b.id);
        // The layers the per-rendition audio is merged from stay as they are.
        assert_eq!(b.audio, a.audio, "audio of {}", b.id);
        assert_eq!(b.audio_tracks, a.audio_tracks, "audio_tracks of {}", b.id);
        for (rb, ra) in b.renditions.iter().zip(&a.renditions) {
            assert_eq!(rb.audio, ra.audio, "audio of rendition {}", rb.id);
        }
    }
    for (b, a) in before
        .transcode_profiles
        .iter()
        .zip(&after.transcode_profiles)
    {
        assert_eq!(b.audio, a.audio, "audio of profile {}", b.id);
    }
}
