//! The canonical line for a command.

use vsa_types::Command;

/// The canonical one-line form of `cmd`, in screenshot pixels. Parsing it
/// again with [`crate::parse_line`] gives back an equal command.
///
/// A thin wrapper over `Command`'s `Display`, which lives in `vsa-types` so
/// that every crate producing commands builds the same line.
pub fn format_command(cmd: &Command) -> String {
    cmd.to_string()
}
