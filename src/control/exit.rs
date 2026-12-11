/*
Chronokeep Portal - RFID Tag Reading Software
Copyright (C) 2026 James Sentinella

This program is free software: you can redistribute it and/or modify
it under the terms of the GNU Affero General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU Affero General Public License for more details.

You should have received a copy of the GNU Affero General Public License
along with this program.  If not, see <https://www.gnu.org/licenses/>.
 */

//! What happens after the portal program stops. Shutdown, restart and update
//! requests (from the control socket, the web page or the screen) only record
//! the action here and stop the program; `main` runs the OS command once every
//! thread has stopped and all reads are saved.

use std::{env, net::TcpStream, path::Path, process::Command, sync::{Arc, Mutex}};

use crate::control::{socket::UPDATE_SCRIPT_ENV, Control};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExitAction {
    /// Just stop the program.
    #[default]
    Quit,
    /// Shut the computer down.
    Shutdown,
    /// Restart the portal service.
    Restart,
    /// Run the update script.
    Update,
}

impl ExitAction {
    /// How Chronokeep Remote is told about this action, in the last heartbeat.
    pub fn reason(self) -> &'static str {
        match self {
            ExitAction::Quit => "quit",
            ExitAction::Shutdown => "shutdown",
            ExitAction::Restart => "restart",
            ExitAction::Update => "update",
        }
    }

    /// The OS command to run for this action on Linux, or None when there's
    /// nothing to run. `update_script` is the PORTAL_UPDATE_SCRIPT value.
    pub fn command(self, update_script: Option<String>) -> Result<Option<(String, Vec<String>)>, String> {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match self {
            ExitAction::Quit => Ok(None),
            ExitAction::Shutdown => Ok(Some((String::from("sudo"), args(&["shutdown", "-h", "now"])))),
            ExitAction::Restart => Ok(Some((String::from("sudo"), args(&["systemctl", "restart", "portal"])))),
            ExitAction::Update => match update_script {
                Some(path) if !path.trim().is_empty() => Ok(Some((path, Vec::new()))),
                _ => Err(format!("update script environment variable ({UPDATE_SCRIPT_ENV}) not set")),
            },
        }
    }
}

/// Checks that `action` can run on this computer, so a request can be refused
/// while portal is still running instead of stopping for something that won't
/// happen. `os` is the platform name; `update_script` is the PORTAL_UPDATE_SCRIPT value.
pub fn check(action: ExitAction, os: &str, update_script: Option<String>) -> Result<(), String> {
    if action == ExitAction::Quit {
        return Ok(());
    }
    if os != "linux" {
        return Err(format!("not supported on this platform ({os})"));
    }
    match action.command(update_script)? {
        Some((program, _)) if action == ExitAction::Update && !Path::new(&program).is_file() => {
            Err(format!("update script not found ({program})"))
        },
        _ => Ok(()),
    }
}

/// Records `action` and stops the program. The control loop then stops every
/// thread and saves all reads before `main` runs the action.
pub fn begin(control: &Arc<Mutex<Control>>, keepalive: &Arc<Mutex<bool>>, action: ExitAction, control_port: u16) {
    if let Ok(mut c) = control.lock() {
        c.request_exit(action);
    }
    if let Ok(mut ka) = keepalive.lock() {
        println!("Starting program stop sequence ({action:?}).");
        *ka = false;
    }
    // connect to ensure the control loop exits its accept call
    _ = TcpStream::connect(format!("127.0.0.1:{control_port}"));
}

/// Runs the OS command for `action`. Called by `main` after everything has
/// stopped. Waits for the command so it isn't cut off when the program exits.
pub fn run(action: ExitAction) {
    if action == ExitAction::Quit {
        return;
    }
    let update_script = env::var(UPDATE_SCRIPT_ENV).ok();
    if let Err(e) = check(action, env::consts::OS, update_script.clone()) {
        println!("Unable to {action:?}: {e}");
        return;
    }
    let (program, args) = match action.command(update_script) {
        Ok(Some(c)) => c,
        Ok(None) => return,
        Err(e) => {
            println!("Unable to {action:?}: {e}");
            return;
        }
    };
    if action == ExitAction::Update {
        update_then_restart(&program, run_command);
        return;
    }
    println!("Sending {action:?} command to the OS.");
    if run_command(&program, &args) {
        println!("{action:?} command sent to OS successfully.");
    }
}

/// Runs a command and waits for it. True if it ran and succeeded.
fn run_command(program: &str, args: &[String]) -> bool {
    match Command::new(program).args(args).status() {
        Ok(status) if status.success() => true,
        Ok(status) => {
            println!("{program} failed: {status}");
            false
        },
        Err(e) => {
            println!("Error running {program}: {e}");
            false
        },
    }
}

/// How many times the update script is run. It stops with an error after replacing itself
/// with a newer version, asking to be run again.
const UPDATE_ATTEMPTS: usize = 2;

/// Runs the update script, then starts portal again. The script restarts the service itself
/// when it installs something, which ends this program, so getting past it means portal
/// wasn't restarted. Before, updating when there was nothing to install, or when the script
/// updated itself first, left portal stopped.
fn update_then_restart<F: FnMut(&str, &[String]) -> bool>(script: &str, mut run: F) {
    for _ in 0..UPDATE_ATTEMPTS {
        println!("Running the update script.");
        make_executable(script);
        if run(script, &[]) {
            break;
        }
    }
    println!("Portal wasn't restarted by the update script; restarting it now.");
    if let Ok(Some((program, args))) = ExitAction::Restart.command(None) {
        run(&program, &args);
    }
}

/// Makes sure the update script can be run. It replaces itself when there's a newer version,
/// and marks that executable with sudo, which needs a password portal doesn't have.
fn make_executable(_path: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(_path) {
            let mode = meta.permissions().mode();
            if mode & 0o100 == 0 {
                if let Err(e) = std::fs::set_permissions(_path, std::fs::Permissions::from_mode(mode | 0o755)) {
                    println!("Unable to make {_path} executable: {e}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
