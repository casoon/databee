//! Colour policy and the shared styling of human-readable output.

use std::sync::OnceLock;

use clap::ValueEnum;
use databee_model::{Diagnostic, Severity};
use runemark::{ColorMode, Console, Tone};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ColorArg {
    #[default]
    Auto,
    Always,
    Never,
}

impl From<ColorArg> for ColorMode {
    fn from(value: ColorArg) -> ColorMode {
        match value {
            ColorArg::Auto => ColorMode::Auto,
            ColorArg::Always => ColorMode::Always,
            ColorArg::Never => ColorMode::Never,
        }
    }
}

static MODE: OnceLock<ColorMode> = OnceLock::new();

pub fn set_mode(mode: ColorArg) {
    let _ = MODE.set(mode.into());
}

fn mode() -> ColorMode {
    MODE.get().copied().unwrap_or_default()
}

/// Console for text on standard output.
pub fn out() -> Console {
    Console::stdout(mode())
}

/// Console for text on standard error.
pub fn err() -> Console {
    Console::stderr(mode())
}

/// Console that never styles, for streams that carry an artifact.
pub fn plain() -> Console {
    Console::new(ColorMode::Never, false)
}

pub fn tone(severity: Severity) -> Tone {
    match severity {
        Severity::Error => Tone::Error,
        Severity::Warning => Tone::Warning,
        Severity::Info => Tone::Info,
    }
}

/// The lower-case severity word, in the severity's tone.
pub fn severity(console: Console, severity: Severity) -> String {
    let word = match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
    };
    console.paint(tone(severity), word)
}

/// `error DB-XXX-000: message (file path)` with the severity word styled.
pub fn diagnostic_line(console: Console, d: &Diagnostic) -> String {
    format!("{} {d}", severity(console, d.severity))
}
