//! Platform-independent core of cyhm: configuration, speech-to-text and LLM
//! backends, and the pipeline that joins them. It does no audio capture and no
//! text insertion, so the desktop daemon and a future Android app can share it.

pub mod config;
pub mod format;
pub mod llm;
pub mod pipeline;
pub mod prompt;
pub mod stt;
pub mod wav;

pub use config::Config;
pub use pipeline::{Dictation, Pipeline};
pub use stt::Audio;
