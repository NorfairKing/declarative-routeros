use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::exit;

use clap::Args;


use crate::commands::preflight::preflight;
use crate::report;
use crate::session::{combine_to_session_settings, connect, contents_of, upload, SessionFlags};

/// The half that is allowed to fail: the router is still there either way.
#[derive(Debug, Clone, Args)]
pub struct ImportFlags {
    #[command(flatten)]
    session: SessionFlags,
    #[arg()]
    script_file: PathBuf,
}

pub struct ImportSettings {
    script_file: PathBuf,
}

pub fn import_settings_for(script_file: &Path) -> ImportSettings {
    ImportSettings {
        script_file: script_file.to_path_buf(),
    }
}

const REMOTE_FILENAME: &str = "declarative-routeros-import.rsc";

pub fn command(flags: ImportFlags) -> Result<(), ssh2::Error> {
    let session_settings = combine_to_session_settings(flags.session);
    if !preflight(session_settings.clone(), &flags.script_file)? {
        exit(1)
    }
    let session = connect(session_settings)?;
    match import_over(&session, import_settings_for(&flags.script_file)) {
        Imported::Done => Ok(()),
        Imported::Refused => exit(1),
        Imported::Lost(complaint) => report::fatal("Lost the router while it was importing.", &complaint),
    }
}

pub enum Imported {
    Done,
    /// Reported already, with what it means for the router.
    Refused,
    /// Whether the router imported it is not something this can tell.
    Lost(String),
}

pub fn import_over(session: &ssh2::Session, import_settings: ImportSettings) -> Imported {
    let remote_filename = Path::new(REMOTE_FILENAME);
    if let Err(complaint) = upload(
        session,
        remote_filename,
        &contents_of(&import_settings.script_file),
    ) {
        return Imported::Lost(complaint.to_string());
    }
    import(session, remote_filename)
}

/// RouterOS says nothing about an import run over ssh, though the same command
/// on a console prints every line, so the exit status is the only verdict.
fn import(session: &ssh2::Session, remote_filename: &Path) -> Imported {
    let import_command = format!("/import file={}", remote_filename.display());
    report::detail(&format!("running: {}", import_command));

    let mut channel = match session.channel_session() {
        Ok(channel) => channel,
        Err(complaint) => return Imported::Lost(complaint.to_string()),
    };
    if let Err(complaint) = channel.exec(&import_command) {
        return Imported::Lost(complaint.to_string());
    }
    let mut response = String::new();
    // Which stream RouterOS uses is not worth finding out the hard way.
    for stream in ["stdout", "stderr"] {
        let read = if stream == "stdout" {
            channel.read_to_string(&mut response)
        } else {
            channel.stderr().read_to_string(&mut response)
        };
        if let Err(complaint) = read {
            report::warn(&format!("Could not read the router's {}: {}", stream, complaint));
        }
    }
    let exit_status = match channel.wait_close().and_then(|()| channel.exit_status()) {
        Ok(exit_status) => exit_status,
        Err(complaint) => return Imported::Lost(complaint.to_string()),
    };

    for line in response.lines().map(str::trim).filter(|line| !line.is_empty()) {
        report::detail(line);
    }

    if exit_status == 0 {
        Imported::Done
    } else {
        report::problem(&format!("The router refused the file, exit code {}.", exit_status));
        report::detail("An import stops at the line that fails and keeps everything above it, so how much was applied is not something this can tell you.");
        report::detail("Read the router before running this again.");
        Imported::Refused
    }
}
