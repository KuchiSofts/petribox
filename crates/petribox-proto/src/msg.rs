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

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    BadPath,
    NoSpace,
    Checksum,
    Io,
    Protocol,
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
}

/// What the host sends. No message asks the host for anything.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub enum HostMsg {
    StatsRequest,
    CopyBegin { name: String },
    MakeDir { path: String },
    FileBegin { path: String, size: u64 },
    FileEnd { sha256: String },
    CopyEnd,
    CopyCancel,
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
