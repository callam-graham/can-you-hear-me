//! Quiet clips in `eval/audio/` must give empty text without reaching a
//! backend, because Whisper invents sentences for silence.

use cyhm_core::{Audio, Config, Pipeline};

/// The stt backend points at a closed port, so reaching it is an error.
const CONFIG: &str = r#"
profile = "only"
[profiles.only]
stt = "closed"
[stt.closed]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
"#;

fn clip(name: &str) -> Audio {
    let path = format!("{}/../../eval/audio/{name}", env!("CARGO_MANIFEST_DIR"));
    Audio::wav(std::fs::read(&path).unwrap_or_else(|error| panic!("{path}: {error}")))
}

async fn dictate(audio: &Audio) -> anyhow::Result<cyhm_core::Dictation> {
    Pipeline::new(Config::parse(CONFIG).unwrap()).unwrap().dictate("only", audio).await
}

#[tokio::test]
async fn silent_clips_are_not_transcribed() {
    for name in ["silence.wav", "room-noise.wav"] {
        let dictation = dictate(&clip(name)).await.unwrap_or_else(|error| panic!("{name}: {error:#}"));
        assert!(dictation.silent, "{name}");
        assert_eq!(dictation.text, "", "{name}");
        assert!(dictation.warnings.is_empty(), "{name}");
    }
}

#[tokio::test]
async fn sound_is_transcribed() {
    // A full-scale square wave is loud enough for anyone.
    let mut bytes = clip("silence.wav");
    let data = bytes.bytes.len() - 32000;
    for (i, pair) in bytes.bytes[data..].as_chunks_mut::<2>().0.iter_mut().enumerate() {
        *pair = if i / 20 % 2 == 0 { i16::MAX } else { i16::MIN }.to_le_bytes();
    }
    let error = dictate(&bytes).await.unwrap_err();
    assert!(format!("{error:#}").contains("every speech-to-text backend failed"), "{error:#}");
}

#[tokio::test]
async fn unmeasurable_formats_are_transcribed() {
    let ogg = Audio { bytes: b"OggS".to_vec(), format: "ogg".into() };
    assert!(dictate(&ogg).await.is_err());
}
