//! Starting a sandbox's supervisor as a process of its own, for `petri run
//! --detach` and for the Petribox app.

use crate::control::{Request, State, Status, request};
use crate::os;
use crate::paths::{DataPaths, scrub};
use crate::spec::VmSpec;
use crate::{Error, Result};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

/// How often a background start is looked at.
const POLL: Duration = Duration::from_millis(100);
/// How long one status request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);

/// What the background process wrote on a line of its standard output.
enum Said {
    /// The sandbox's control socket is up. This is its id.
    Id(String),
    Failed(Error),
    Nothing,
}

fn child_said(line: Option<io::Result<String>>) -> Said {
    let Some(Ok(line)) = line else {
        return Said::Nothing;
    };
    let Ok(value) = serde_json::from_str::<Value>(&line) else {
        return Said::Nothing;
    };
    if let Some(id) = value["id"].as_str() {
        return Said::Id(id.to_string());
    }
    let error = &value["error"];
    match (error["code"].as_str(), error["message"].as_str()) {
        (Some(code), Some(message)) => Said::Failed(Error::remote(code, message.to_string())),
        _ => Said::Nothing,
    }
}

/// The error for a background process that ended without a word on its
/// standard output: the first line it left on its error output, if any.
fn silent_end(child: &mut Child) -> Error {
    let mut said = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut said);
    }
    let first = said.lines().map(str::trim).find(|line| !line.is_empty());
    Error::Engine(scrub(
        first.unwrap_or("the sandbox process ended without saying why"),
    ))
}

/// Starts `petri supervise` as a process of its own and waits until the guest
/// has reported, or has run out of time to. `petri` is the path of
/// `petri.exe`; `on_id` hears the sandbox's id as soon as it has one.
pub fn start_supervisor(
    petri: &Path,
    paths: &DataPaths,
    spec: &VmSpec,
    on_id: &mut dyn FnMut(&str),
) -> Result<Status> {
    const CONTEXT: &str = "starting the sandbox in the background";
    let closed_early = || Error::Engine("the sandbox closed while it was starting".into());
    if !petri.is_file() {
        return Err(Error::Engine(format!(
            "{} is missing; reinstall Petribox",
            petri.file_name().unwrap_or_default().to_string_lossy()
        )));
    }
    let mut command = Command::new(petri);
    command
        .arg("supervise")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = os::spawn_detached(&mut command)?;
    if let Some(stdin) = child.stdin.take() {
        // If the process is gone already, what it wrote says why.
        let _ = serde_json::to_writer(stdin, spec);
    }
    let stdout = child.stdout.take().ok_or_else(closed_early)?;
    let mut lines = BufReader::new(stdout).lines();
    let id = match child_said(lines.next()) {
        Said::Id(id) => id,
        Said::Failed(error) => return Err(error),
        Said::Nothing => return Err(silent_end(&mut child)),
    };
    on_id(&id);
    let run_dir = paths.run().join(&id);
    loop {
        match request(&run_dir, &Request::Status, REQUEST_TIMEOUT) {
            Ok(status) if status.state == State::Closing => return Err(closed_early()),
            Ok(status) if status.state != State::Starting => return Ok(status),
            _ => {}
        }
        if child
            .try_wait()
            .map_err(|e| Error::io(CONTEXT, e))?
            .is_some()
        {
            return Err(match child_said(lines.next()) {
                Said::Failed(error) => error,
                _ => closed_early(),
            });
        }
        sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_background_process_says_first() {
        let said = |line: &str| child_said(Some(Ok(line.to_string())));
        assert!(matches!(said(r#"{"id":"3fa9c2d1"}"#), Said::Id(id) if id == "3fa9c2d1"));
        let failed = said(r#"{"error":{"code":"missing_image","message":"No ubuntu image yet."}}"#);
        let Said::Failed(error) = failed else {
            panic!("expected an error")
        };
        assert_eq!(
            (error.code(), error.to_string()),
            ("missing_image", "No ubuntu image yet.".to_string())
        );
        assert!(matches!(child_said(None), Said::Nothing));
        assert!(matches!(said("hello"), Said::Nothing));
        assert!(matches!(said(r#"{"id":7}"#), Said::Nothing));
    }

    #[test]
    fn a_missing_petri_exe_is_a_clear_error() {
        let d = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: d.path().join("data"),
        };
        let spec = crate::config::resolve("ubuntu", &Default::default(), 4).unwrap();
        let error =
            start_supervisor(&d.path().join("petri.exe"), &paths, &spec, &mut |_| {}).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("petri.exe"), "{text}");
        assert!(
            !text.contains(&d.path().display().to_string()),
            "no folder names: {text}"
        );
    }
}
