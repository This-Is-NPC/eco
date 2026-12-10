//! The core: sessions, prompts and events. It knows no provider, audio or
//! network library — only the ports in `crate::ports`.

pub mod action;
pub mod assistant;
pub mod billing;
pub mod call_detect;
pub mod channel;
pub mod cleanup_crf;
pub mod cleanup_safety;
pub mod diarization;
pub mod echo;
pub mod events;
pub mod hub;
pub mod index;
pub mod linkage;
pub mod loudness;
pub mod markdown;
pub mod notifications;
pub mod people;
pub mod prompts;
pub mod replacements;
pub mod segmenter;
pub mod session;
pub mod transcribers;
pub mod vocabulary;
