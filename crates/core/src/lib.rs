//! AI Pendrive core: hardware detection, the Hugging Face catalogue, GGUF
//! inspection, fit/speed estimation, launching and monitoring.
//! The command-line tool and the desktop app are thin layers over this crate.

pub mod analyze;
pub mod config;
pub mod gguf;
pub mod hardware;
pub mod hf;
pub mod launch;
pub mod library;
pub mod status;
pub mod util;
