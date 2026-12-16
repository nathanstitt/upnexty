//! The seam between this crate and the board's command-line tools.

use std::io;
use std::process::{Command, ExitStatus};

/// Runs a command and returns its output.
///
/// Every command in this crate goes through a `Runner`, so tests never touch
/// the hardware. That is a hard requirement: a test that ran `killall
/// wpa_supplicant` for real could take down wlan0, and adb shares the USB
/// gadget with the only other route to the board.
pub trait Runner {
    /// Runs `program` with `args` and returns stdout followed by stderr.
    /// A non-zero exit is an error that still carries that output.
    fn run(&self, program: &str, args: &[&str]) -> Result<String, RunError>;
}

impl<R: Runner + ?Sized> Runner for &R {
    fn run(&self, program: &str, args: &[&str]) -> Result<String, RunError> {
        (**self).run(program, args)
    }
}

/// A command that could not run, or that exited with a failure.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("cannot run {program}")]
    Spawn {
        program: String,
        #[source]
        source: io::Error,
    },
    #[error("{program} failed ({status}): {}", output.trim())]
    Failed {
        program: String,
        /// The exit status as text, for example `exit status: 1`.
        status: String,
        /// Stdout followed by stderr.
        output: String,
    },
}

impl RunError {
    /// The output of a command that ran and failed; empty if it did not run.
    pub fn output(&self) -> &str {
        match self {
            Self::Spawn { .. } => "",
            Self::Failed { output, .. } => output,
        }
    }
}

/// Runs commands for real. Use it only on the board.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExecRunner;

impl Runner for ExecRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<String, RunError> {
        let out = Command::new(program)
            .args(args)
            .output()
            .map_err(|source| RunError::Spawn {
                program: program.to_owned(),
                source,
            })?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        if out.status.success() {
            Ok(text)
        } else {
            Err(failed(program, out.status, text))
        }
    }
}

fn failed(program: &str, status: ExitStatus, output: String) -> RunError {
    RunError::Failed {
        program: program.to_owned(),
        status: status.to_string(),
        output,
    }
}
