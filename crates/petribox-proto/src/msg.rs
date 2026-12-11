//! The messages. Control messages are JSON inside `Frame::Msg`; file data
//! travels in `Frame::Chunk`.
use crate::MAX_TEXT;
use crate::frame::ProtoError;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentFacts {
    pub cpus: u32,
    pub mem_kb: u64,
    pub used_kb: u64,
    pub nics: u32,
    pub cpu_name: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GuestStats {
    pub cpu_percent: f32,
    pub mem_used_kb: u64,
    pub mem_total_kb: u64,
    pub disk_free_kb: u64,
}

/// One reading of a guest process.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProcSample {
    pub pid: u32,
    /// False once the process has ended; the numbers are then zero.
    pub alive: bool,
    /// Of one CPU, so a process busy on two CPUs reads 200.
    pub cpu_percent: f32,
    pub rss_kb: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    BadPath,
    NoSpace,
    Checksum,
    Io,
    Protocol,
    /// A program to run does not exist. Since agent version 2.
    NotFound,
}

/// What the agent sends.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub enum GuestMsg {
    Hello {
        version: u32,
        facts: AgentFacts,
    },
    Stats(GuestStats),
    /// A copy started; `name` is the free name the agent picked on the Desktop.
    Started {
        name: String,
    },
    Ok,
    Error {
        code: ErrorCode,
        detail: String,
    },
    /// The program a `Run` asked for started.
    RunStarted {
        pid: u32,
    },
    /// Some of what it printed: `err` for its error output. Invalid UTF-8
    /// is replaced.
    Output {
        err: bool,
        text: String,
    },
    /// It ended: by itself with `code`, by `signal`, or ended by the agent
    /// at its time limit.
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
        timed_out: bool,
    },
    Proc(ProcSample),
    /// One entry of a fetch: a folder, or a file whose `size` bytes follow
    /// in `Chunk` frames and then `FileEnd`. `path` starts with the name of
    /// what was asked for, and a folder comes before what is in it.
    FetchItem {
        path: String,
        dir: bool,
        size: u64,
    },
    /// The SHA-256 of the file just sent, as 64 hex digits.
    FileEnd {
        sha256: String,
    },
}

/// What the host sends. No message asks the host for anything.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub enum HostMsg {
    StatsRequest,
    CopyBegin {
        name: String,
    },
    MakeDir {
        path: String,
    },
    FileBegin {
        path: String,
        size: u64,
    },
    FileEnd {
        sha256: String,
    },
    CopyEnd,
    CopyCancel,
    /// Run `argv` as the desktop user in `cwd`, a folder relative to its
    /// home (the home itself when `None`), and end it after `timeout_s`.
    Run {
        argv: Vec<String>,
        cwd: Option<String>,
        timeout_s: u32,
    },
    /// End the running program and everything it started.
    RunCancel,
    ProcStats {
        pid: u32,
    },
    /// Send the file or folder at `path`, relative to the desktop user's
    /// home, to the host. Since version 3.
    FetchBegin {
        path: String,
    },
    /// Stop sending; the agent answers `Error` or `Ok` and sends no more.
    FetchCancel,
}

pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    serde_json::to_vec(msg).expect("these messages always serialize")
}

/// Parses a message strictly: unknown fields and strings over `MAX_TEXT`
/// are refused.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ProtoError> {
    let bad = |why: String| ProtoError::BadMessage(why);
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| bad(e.to_string()))?;
    if !strings_fit(&value) {
        return Err(bad("a text longer than the limit".into()));
    }
    serde_json::from_value(value).map_err(|e| bad(e.to_string()))
}

fn strings_fit(value: &serde_json::Value) -> bool {
    use serde_json::Value;
    match value {
        Value::String(s) => s.len() <= MAX_TEXT,
        Value::Array(items) => items.iter().all(strings_fit),
        Value::Object(map) => map
            .iter()
            .all(|(k, v)| k.len() <= MAX_TEXT && strings_fit(v)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let msgs = [
            GuestMsg::Hello {
                version: 1,
                facts: AgentFacts {
                    cpus: 4,
                    mem_kb: 4_000_000,
                    used_kb: 600_000,
                    nics: 1,
                    cpu_name: "Intel".into(),
                },
            },
            GuestMsg::Stats(GuestStats {
                cpu_percent: 12.5,
                mem_used_kb: 1,
                mem_total_kb: 2,
                disk_free_kb: 3,
            }),
            GuestMsg::Started {
                name: "a (2)".into(),
            },
            GuestMsg::Ok,
            GuestMsg::Error {
                code: ErrorCode::NoSpace,
                detail: "full".into(),
            },
        ];
        for m in msgs {
            assert_eq!(decode::<GuestMsg>(&encode(&m)).unwrap(), m);
        }
        let h = HostMsg::FileBegin {
            path: "a/b".into(),
            size: 9,
        };
        assert_eq!(decode::<HostMsg>(&encode(&h)).unwrap(), h);
    }

    #[test]
    fn run_and_watch_messages_round_trip() {
        let host = [
            HostMsg::Run {
                argv: vec!["sh".into(), "-c".into(), "echo hi".into()],
                cwd: Some("Desktop".into()),
                timeout_s: 600,
            },
            HostMsg::RunCancel,
            HostMsg::ProcStats { pid: 42 },
        ];
        for m in host {
            assert_eq!(decode::<HostMsg>(&encode(&m)).unwrap(), m);
        }
        let guest = [
            GuestMsg::RunStarted { pid: 42 },
            GuestMsg::Output {
                err: true,
                text: "oops\n".into(),
            },
            GuestMsg::Exited {
                code: Some(3),
                signal: None,
                timed_out: false,
            },
            GuestMsg::Proc(ProcSample {
                pid: 42,
                alive: true,
                cpu_percent: 99.5,
                rss_kb: 1024,
            }),
        ];
        for m in guest {
            assert_eq!(decode::<GuestMsg>(&encode(&m)).unwrap(), m);
        }
    }

    #[test]
    fn copy_out_messages_round_trip() {
        let host = [
            HostMsg::FetchBegin {
                path: "Desktop/report".into(),
            },
            HostMsg::FetchCancel,
        ];
        for m in host {
            assert_eq!(decode::<HostMsg>(&encode(&m)).unwrap(), m);
        }
        let guest = [
            GuestMsg::FetchItem {
                path: "report/a.txt".into(),
                dir: false,
                size: 12,
            },
            GuestMsg::FileEnd {
                sha256: "ab".repeat(32),
            },
        ];
        for m in guest {
            assert_eq!(decode::<GuestMsg>(&encode(&m)).unwrap(), m);
        }
    }

    #[test]
    fn unknown_fields_are_refused() {
        assert!(decode::<GuestMsg>(br#"{"Started":{"name":"a","x":1}}"#).is_err());
        assert!(decode::<GuestMsg>(br#"{"Hello":{"version":1,"facts":{"cpus":1,"mem_kb":1,"used_kb":1,"nics":1,"cpu_name":"x","extra":2}}}"#).is_err());
        assert!(decode::<GuestMsg>(br#"{"Nope":null}"#).is_err());
    }

    #[test]
    fn text_over_64_kib_is_refused() {
        let long = GuestMsg::Error {
            code: ErrorCode::Io,
            detail: "x".repeat(MAX_TEXT + 1),
        };
        assert!(decode::<GuestMsg>(&encode(&long)).is_err());
        let fits = GuestMsg::Error {
            code: ErrorCode::Io,
            detail: "x".repeat(MAX_TEXT),
        };
        assert!(decode::<GuestMsg>(&encode(&fits)).is_ok());
    }

    #[test]
    fn trailing_bytes_are_refused() {
        assert!(decode::<GuestMsg>(br#""Ok" x"#).is_err());
    }
}
