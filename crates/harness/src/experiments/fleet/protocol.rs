//! The fleet wire protocol (plan 4.3): one typed message set, two codings.
//!
//! Over an SSH host the session itself authenticates and encrypts, so frames
//! travel as newline-delimited JSON. Over an outbound worker the worker dials
//! the controller and proves a registered shared token; after the handshake
//! every frame is AES-256-GCM sealed with a per-session key, sequenced so a
//! replayed or reordered frame fails to open.
//!
//! Unknown message types decode as [`Msg::Unknown`] and never fail a run:
//! forward compatibility stays honest instead of fatal.

use aes_gcm::{
    aead::{Aead, KeyInit, Nonce, Payload},
    Aes256Gcm,
};
use base64::{
    engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD},
    Engine,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Protocol revision both sides must agree on.
pub const PROTOCOL: u32 = 1;
/// Largest single frame accepted on either side, after base64 decode of the
/// whole line. Bounds memory for one chunked file part.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
/// Domain separators for the auth proof and the session key.
const AUTH_INFO: &[u8] = b"entropy-fleet-auth-v1";
const SESSION_INFO: &[u8] = b"entropy-fleet-session-v1";
/// Direction bytes bound into every sealed frame: a worker frame reflected
/// back as a controller frame fails authentication.
pub const DIR_WORKER: u8 = 1;
pub const DIR_CONTROLLER: u8 = 2;

/// How a measurement attempt ended. Reported only in a terminal handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The verifier ran to completion inside its lease and budget.
    Completed,
    /// The verifier exited non-zero, or its report was missing or invalid.
    Failed,
    /// The budget elapsed; the worker killed the job at the cap.
    Timeout,
    /// The controller asked for cancellation and the worker honoured it.
    Canceled,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Canceled => "canceled",
        }
    }
}

/// One transferred file, named relative to the job, sealed by its digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRef {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
}

/// One lease the worker held, for the audit record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRef {
    pub resource: String,
    pub ticket: String,
}

/// What a worker honestly remembers about one attempt after a restart.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reconciled {
    pub attempt: String,
    /// `pre_run`, `bundle`, `running` or `terminal`.
    pub phase: String,
    pub bundle_digest: Option<String>,
    pub outcome: Option<Outcome>,
    pub exit_code: Option<i32>,
    pub gpu_seconds: Option<u64>,
    pub start_epoch: Option<u64>,
    pub end_epoch: Option<u64>,
    pub error: Option<String>,
    pub artifacts: Vec<ArtifactRef>,
}

impl Reconciled {
    /// A reconciliation only finalizes an attempt when it is terminal.
    pub fn is_terminal(&self) -> bool {
        self.phase == "terminal" && self.outcome.is_some()
    }
}

/// Every message of the fleet protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Msg {
    // ---- controller -> worker ------------------------------------------------
    /// Outbound handshake reply: the server nonce that completes the session
    /// key. Never sent over SSH, which authenticates by other means.
    Ready { nonce: String },
    /// One chunk of a bundle file, base64 in `data`. Chunks arrive in order.
    BundleFile {
        attempt: String,
        name: String,
        sha256: String,
        bytes: u64,
        chunk: u32,
        chunks: u32,
        data: String,
    },
    /// The bundle is complete; `digest` is the digest both sides must compute
    /// over the sorted file list.
    BundleDone { attempt: String, digest: String },
    /// Start the measurement under the declared bound. `deadline` is an epoch
    /// second cap the worker enforces itself.
    Run {
        attempt: String,
        verifier: String,
        digest: String,
        workload: String,
        baseline: String,
        gpu_seconds: u64,
        deadline: u64,
        /// The controller's artifact limits. The worker applies them itself.
        #[serde(default)]
        file_max: u64,
        #[serde(default)]
        total_max: u64,
    },
    /// Abort the job, release the leases and hand off terminally.
    Cancel { attempt: String, reason: String },
    /// An acknowledgement of a received reconciliation. `fresh` lets a
    /// redispatch proceed, `escalate` stops the worker, `refetch` asks it to
    /// re-transfer the durable artifacts of a terminal attempt so the
    /// controller's evidence becomes complete again.
    Ack { note: String },

    // ---- worker -> controller ----------------------------------------------
    /// First frame from the worker. The token never travels: `nonce` is a
    /// fresh random client value and `proof` proves possession of the
    /// registered token as SHA-256(AUTH_INFO || token || worker || nonce).
    Hello {
        protocol: u32,
        worker: String,
        nonce: String,
        proof: String,
    },
    /// A restarted worker reports what it durably remembers about an attempt.
    Reconcile { state: Reconciled },
    /// Best-effort machine profile (GPU, SDK, host). Recorded, never trusted
    /// for policy.
    Caps {
        info: std::collections::BTreeMap<String, String>,
    },
    /// The bundle arrived whole and its digest matched.
    BundleVerified { attempt: String, digest: String },
    /// The verifier program matched its registered digest.
    VerifierBound {
        attempt: String,
        verifier: String,
        digest: String,
    },
    /// A lease was granted. `resource` is `gpu` or `build-quiet`.
    Lease {
        attempt: String,
        resource: String,
        ticket: String,
    },
    LeaseReleased {
        attempt: String,
        resource: String,
        ticket: String,
    },
    /// Inside the lease, immediately before dispatch.
    Start { attempt: String, epoch: u64 },
    /// Inside the lease, immediately after observed completion.
    End { attempt: String, epoch: u64 },
    /// Worker liveness while it owns the attempt.
    Beat { attempt: String, seq: u64, at: u64 },
    /// A bounded display tail of the verifier output. Evidence is the
    /// transferred artifact, never this tail.
    LogTail { attempt: String, data: String },
    /// One chunk of a transferred artifact, base64 in `data`.
    Artifact {
        attempt: String,
        name: String,
        sha256: String,
        bytes: u64,
        chunk: u32,
        chunks: u32,
        data: String,
    },
    /// The terminal handoff. Only this frame finalizes an attempt.
    Done {
        attempt: String,
        outcome: Outcome,
        exit_code: Option<i32>,
        gpu_seconds: u64,
        start_epoch: Option<u64>,
        end_epoch: Option<u64>,
        error: Option<String>,
        artifacts: Vec<ArtifactRef>,
        leases: Vec<LeaseRef>,
    },
    /// A fatal worker error before any terminal handoff.
    Fault {
        attempt: Option<String>,
        message: String,
    },
    /// Well-formed but not understood by this build. Never fails a run.
    Unknown { kind: String },
}

impl Msg {
    /// True for messages the worker sends and the controller receives.
    pub fn from_worker(&self) -> bool {
        matches!(
            self,
            Self::Hello { .. }
                | Self::Reconcile { .. }
                | Self::Caps { .. }
                | Self::BundleVerified { .. }
                | Self::VerifierBound { .. }
                | Self::Lease { .. }
                | Self::LeaseReleased { .. }
                | Self::Start { .. }
                | Self::End { .. }
                | Self::Beat { .. }
                | Self::LogTail { .. }
                | Self::Artifact { .. }
                | Self::Done { .. }
                | Self::Fault { .. }
                | Self::Unknown { .. }
        )
    }
}

/// One safe path component: no separator, no control character, not `.` or
/// `..`, and short.
pub(super) fn component(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 200
        && text != "."
        && text != ".."
        && !text.contains(['/', '\\'])
        && !text.chars().any(char::is_control)
}

fn digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Check every field that can name a file, on both sides of the transport.
pub(super) fn validate(msg: &Msg) -> Result<(), String> {
    let refuse = |what: &str| Err(format!("fleet frame invalid: unsafe {what}"));
    let id = |text: &str| super::safe_id(text);
    let files = |all: &[ArtifactRef]| {
        for file in all {
            if !component(&file.name) {
                return refuse("artifact name");
            }
            if !digest(&file.sha256) {
                return refuse("artifact digest");
            }
        }
        Ok(())
    };
    match msg {
        Msg::BundleFile {
            attempt,
            name,
            sha256,
            chunk,
            chunks,
            ..
        }
        | Msg::Artifact {
            attempt,
            name,
            sha256,
            chunk,
            chunks,
            ..
        } => {
            if !id(attempt) {
                return refuse("attempt id");
            }
            if !component(name) {
                return refuse("artifact name");
            }
            if !digest(sha256) {
                return refuse("artifact digest");
            }
            if chunk >= chunks {
                return refuse("chunk number");
            }
            Ok(())
        }
        Msg::Done {
            attempt,
            artifacts,
            leases,
            ..
        } => {
            if !id(attempt) {
                return refuse("attempt id");
            }
            if leases
                .iter()
                .any(|l| !component(&l.resource) || !component(&l.ticket))
            {
                return refuse("lease");
            }
            files(artifacts)
        }
        Msg::Reconcile { state } => {
            if !state.attempt.is_empty() && !id(&state.attempt) {
                return refuse("attempt id");
            }
            files(&state.artifacts)
        }
        Msg::Lease {
            attempt,
            resource,
            ticket,
        }
        | Msg::LeaseReleased {
            attempt,
            resource,
            ticket,
        } => {
            if !id(attempt) || !component(resource) || !component(ticket) {
                return refuse("lease");
            }
            Ok(())
        }
        Msg::Hello { worker, .. } if !id(worker) => refuse("worker id"),
        Msg::Run { verifier, .. } if !id(verifier) => refuse("verifier name"),
        Msg::BundleDone { attempt, .. }
        | Msg::Run { attempt, .. }
        | Msg::Cancel { attempt, .. }
        | Msg::BundleVerified { attempt, .. }
        | Msg::VerifierBound { attempt, .. }
        | Msg::Start { attempt, .. }
        | Msg::End { attempt, .. }
        | Msg::Beat { attempt, .. }
        | Msg::LogTail { attempt, .. }
            if !id(attempt) =>
        {
            refuse("attempt id")
        }
        _ => Ok(()),
    }
}

/// Encode one message as a single newline-terminated JSON line.
pub fn encode(msg: &Msg) -> Result<String, String> {
    let mut line = serde_json::to_string(msg).map_err(|e| format!("encode fleet message: {e}"))?;
    if line.contains('\n') || line.contains('\r') {
        return Err("fleet frame contains a newline".into());
    }
    line.push('\n');
    Ok(line)
}

/// Every `type` value this build understands. A frame with one of these but
/// invalid content is an error; any other type is future compatibility.
const KNOWN_TYPES: [&str; 21] = [
    "ready",
    "bundle_file",
    "bundle_done",
    "run",
    "cancel",
    "ack",
    "hello",
    "reconcile",
    "caps",
    "bundle_verified",
    "verifier_bound",
    "lease",
    "lease_released",
    "start",
    "end",
    "beat",
    "log_tail",
    "artifact",
    "done",
    "fault",
    "unknown",
];

/// Decode one line into a message. Malformed lines are errors; known
/// envelopes with an unknown `type` become [`Msg::Unknown`].
pub fn decode(line: &str) -> Result<Msg, String> {
    let line = line.trim_end_matches(['\n', '\r']);
    if line.is_empty() {
        return Err("empty fleet frame".into());
    }
    if line.len() > MAX_FRAME {
        return Err(format!("fleet frame exceeds {MAX_FRAME} bytes"));
    }
    let value: Value =
        serde_json::from_str(line).map_err(|e| format!("fleet frame is not JSON: {e}"))?;
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or("fleet frame without a type")?
        .to_string();
    match serde_json::from_value::<Msg>(value) {
        Ok(msg) => validate(&msg).map(|()| msg),
        Err(_err) if !KNOWN_TYPES.contains(&kind.as_str()) => Ok(Msg::Unknown { kind }),
        Err(err) => Err(format!("fleet frame invalid: {err}")),
    }
}

/// 32 bytes of operating-system randomness for nonces and salts.
pub fn random_bytes(count: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        out.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    out.truncate(count);
    out
}

fn b64(bytes: &[u8]) -> String {
    // URL-safe base64: tokens and nonces travel through config and argv,
    // so they must never contain '+', '/' or '='.
    URL_SAFE_NO_PAD.encode(bytes)
}

#[allow(dead_code)]
fn unb64(text: &str) -> Result<Vec<u8>, String> {
    STANDARD_NO_PAD
        .decode(text)
        .map_err(|e| format!("base64: {e}"))
}

/// The client session nonce: 32 fresh random bytes, unpadded base64.
pub fn session_nonce() -> String {
    b64(&random_bytes(32))
}

/// The authentication proof for one handshake: SHA-256 over the domain
/// separator, the registered token, the worker id and the client nonce.
/// Possession of the token is proven without ever sending it.
pub fn auth_proof(token: &str, worker: &str, nonce: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(AUTH_INFO);
    hash.update((token.len() as u64).to_le_bytes());
    hash.update(token.as_bytes());
    hash.update(worker.as_bytes());
    hash.update(nonce.as_bytes());
    hex(&hash.finalize())
}

/// Check a presented proof in constant time.
pub fn proof_matches(token: &str, worker: &str, nonce: &str, proof: &str) -> bool {
    secrets_equal(&auth_proof(token, worker, nonce), proof)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit(u32::from(byte >> 4), 16).expect("nibble"));
        out.push(char::from_digit(u32::from(byte & 0x0f), 16).expect("nibble"));
    }
    out
}

/// A nonce for one AES-GCM frame: 12 fresh random bytes.
pub fn frame_nonce() -> [u8; 12] {
    let bytes = random_bytes(12);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&bytes);
    nonce
}

/// Per-session AES-256-GCM keys for the outbound transport. The key binds
/// the registered token and both session nonces, so a recorded handshake
/// cannot be replayed against a later session. Every frame is additionally
/// bound to its direction and sequence number, so a reflected or reordered
/// frame fails to open.
#[derive(Clone)]
pub struct SessionKeys {
    key: [u8; 32],
}

impl SessionKeys {
    /// Derive the session key: SHA-256 over the domain separator, token and
    /// both nonces. Both sides compute the same value from public material;
    /// the token itself never travels.
    pub fn derive(token: &str, client_nonce: &[u8], server_nonce: &[u8]) -> Self {
        let mut hash = Sha256::new();
        hash.update(SESSION_INFO);
        hash.update((token.len() as u64).to_le_bytes());
        hash.update(token.as_bytes());
        hash.update(client_nonce);
        hash.update(server_nonce);
        let digest = hash.finalize();
        let mut key = [0u8; 32];
        key.copy_from_slice(&digest);
        Self { key }
    }

    /// Seal one frame: random nonce prefix plus ciphertext. The additional
    /// authenticated data is the direction byte followed by the direction
    /// sequence number, so neither direction can be substituted for the
    /// other and every sequence position is used exactly once.
    pub fn seal(&self, direction: u8, seq: u64, plain: &[u8]) -> Result<Vec<u8>, String> {
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|e| e.to_string())?;
        let nonce = frame_nonce();
        let mut aad = Vec::with_capacity(9);
        aad.push(direction);
        aad.extend_from_slice(&seq.to_be_bytes());
        let nonce_view = Nonce::<Aes256Gcm>::try_from(&nonce[..])
            .map_err(|_| "nonce has the wrong length".to_string())?;
        let ciphertext = cipher
            .encrypt(
                &nonce_view,
                Payload {
                    msg: plain,
                    aad: &aad,
                },
            )
            .map_err(|e| format!("seal fleet frame: {e}"))?;
        let mut frame = Vec::with_capacity(12 + ciphertext.len());
        frame.extend_from_slice(&nonce);
        frame.extend_from_slice(&ciphertext);
        Ok(frame)
    }

    /// Open one frame produced by [`SessionKeys::seal`] for the same
    /// direction and sequence position. Tampering, reflection, reordering
    /// and replay all fail here.
    pub fn open(&self, direction: u8, seq: u64, frame: &[u8]) -> Result<Vec<u8>, String> {
        if frame.len() < 12 {
            return Err("sealed fleet frame too short".into());
        }
        let (nonce, ciphertext) = frame.split_at(12);
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|e| e.to_string())?;
        let mut aad = Vec::with_capacity(9);
        aad.push(direction);
        aad.extend_from_slice(&seq.to_be_bytes());
        let nonce_view = Nonce::<Aes256Gcm>::try_from(nonce)
            .map_err(|_| "nonce has the wrong length".to_string())?;
        cipher
            .decrypt(
                &nonce_view,
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| "sealed fleet frame failed authentication".to_string())
    }
}

/// Constant-time string comparison for proofs.
pub fn secrets_equal(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_cannot_name_a_verifier_outside_its_directory() {
        for verifier in ["../sh", "/bin/sh", "a/b", "..", ""] {
            let line = serde_json::json!({"type":"run","attempt":"a1","verifier":verifier,
                "digest":"a".repeat(64),"workload":"w","baseline":"b","gpu_seconds":1,"deadline":2});
            assert!(decode(&line.to_string()).is_err(), "{verifier:?}");
        }
    }
    use serde_json::json;

    #[test]
    fn worker_strings_that_could_be_paths_are_refused() {
        let good = "a".repeat(64);
        let frame = |attempt: &str, name: &str, sha256: &str| {
            decode(
                &json!({"type":"artifact","attempt":attempt,"name":name,"sha256":sha256,
                    "bytes":1,"chunk":0,"chunks":1,"data":""})
                .to_string(),
            )
        };
        assert!(frame("a1", "report.json", &good).is_ok());
        for sha256 in ["../../x", "/etc/passwd", &"A".repeat(64), "abc"] {
            assert!(frame("a1", "x", sha256).is_err(), "{sha256}");
        }
        for name in ["", ".", "..", "../x", "a/b", "a\\b", "/x", "a\nb"] {
            assert!(frame("a1", name, &good).is_err(), "{name:?}");
        }
        for attempt in ["", "..", "a/b"] {
            assert!(frame(attempt, "x", &good).is_err(), "{attempt:?}");
        }
        let done = json!({"type":"done","attempt":"a1","outcome":"completed","exit_code":0,
            "gpu_seconds":1,"start_epoch":null,"end_epoch":null,"error":null,"leases":[],
            "artifacts":[{"name":"../x","sha256":good,"bytes":1}]});
        assert!(decode(&done.to_string()).is_err());
    }

    #[test]
    fn encodes_each_message_as_one_terminated_line() {
        for msg in [
            Msg::Hello {
                protocol: PROTOCOL,
                worker: "frame".into(),
                nonce: "abc".into(),
                proof: auth_proof("secret", "frame", "abc"),
            },
            Msg::Ready {
                nonce: "srv".into(),
            },
            Msg::BundleFile {
                attempt: "a1".into(),
                name: "job.json".into(),
                sha256: "0".repeat(64),
                bytes: 3,
                chunk: 0,
                chunks: 1,
                data: "e3o=".into(),
            },
            Msg::BundleDone {
                attempt: "a1".into(),
                digest: "1".repeat(64),
            },
            Msg::Run {
                attempt: "a1".into(),
                verifier: "loom".into(),
                digest: "2".repeat(64),
                workload: "rmsnorm".into(),
                baseline: "3".repeat(40),
                gpu_seconds: 10,
                deadline: 1893456000,
                file_max: 1,
                total_max: 2,
            },
            Msg::Cancel {
                attempt: "a1".into(),
                reason: "operator".into(),
            },
            Msg::Ack {
                note: "recorded".into(),
            },
            Msg::Reconcile {
                state: Reconciled {
                    attempt: "a1".into(),
                    phase: "terminal".into(),
                    bundle_digest: None,
                    outcome: Some(Outcome::Completed),
                    exit_code: Some(0),
                    gpu_seconds: Some(3),
                    start_epoch: Some(100),
                    end_epoch: Some(103),
                    error: None,
                    artifacts: vec![],
                },
            },
            Msg::Caps {
                info: [("host".into(), "frame".into())].into(),
            },
            Msg::BundleVerified {
                attempt: "a1".into(),
                digest: "4".repeat(64),
            },
            Msg::VerifierBound {
                attempt: "a1".into(),
                verifier: "loom".into(),
                digest: "5".repeat(64),
            },
            Msg::Lease {
                attempt: "a1".into(),
                resource: "gpu".into(),
                ticket: "t1".into(),
            },
            Msg::LeaseReleased {
                attempt: "a1".into(),
                resource: "gpu".into(),
                ticket: "t1".into(),
            },
            Msg::Start {
                attempt: "a1".into(),
                epoch: 100,
            },
            Msg::End {
                attempt: "a1".into(),
                epoch: 103,
            },
            Msg::Beat {
                attempt: "a1".into(),
                seq: 1,
                at: 100,
            },
            Msg::LogTail {
                attempt: "a1".into(),
                data: "line\n".into(),
            },
            Msg::Artifact {
                attempt: "a1".into(),
                name: "raw".into(),
                sha256: "6".repeat(64),
                bytes: 1,
                chunk: 0,
                chunks: 1,
                data: "AA==".into(),
            },
            Msg::Done {
                attempt: "a1".into(),
                outcome: Outcome::Completed,
                exit_code: Some(0),
                gpu_seconds: 3,
                start_epoch: Some(100),
                end_epoch: Some(103),
                error: None,
                artifacts: vec![ArtifactRef {
                    name: "raw".into(),
                    sha256: "6".repeat(64),
                    bytes: 1,
                }],
                leases: vec![LeaseRef {
                    resource: "gpu".into(),
                    ticket: "t1".into(),
                }],
            },
            Msg::Fault {
                attempt: Some("a1".into()),
                message: "no lease".into(),
            },
        ] {
            let line = encode(&msg).expect("encode");
            assert!(line.ends_with('\n'), "must be newline terminated");
            assert_eq!(line.matches('\n').count(), 1, "must be one line");
            let decoded = decode(line.trim_end()).expect("decode own frame");
            assert_eq!(decoded, msg, "roundtrip must be exact");
        }
    }

    #[test]
    fn decodes_unknown_future_message_as_unknown() {
        let line = r#"{"type":"toast","extra":true}"#;
        match decode(line).expect("unknown must decode") {
            Msg::Unknown { kind } => assert_eq!(kind, "toast"),
            other => panic!("must be Unknown, got {other:?}"),
        }
    }

    #[test]
    fn rejects_malformed_frames() {
        for bad in [
            "",
            "not json",
            "{}",
            r#"{"type":42}"#,
            r#"{"type":"hello"}"#, // hello without required fields
            &"x".repeat(MAX_FRAME + 1),
        ] {
            assert!(decode(bad).is_err(), "must reject {bad:?}");
        }
    }

    #[test]
    fn aad_binds_direction_and_sequence() {
        let keys = SessionKeys::derive("token", b"client", b"server");
        let frame = keys.seal(DIR_WORKER, 7, b"payload").expect("seal");
        assert_eq!(keys.open(DIR_WORKER, 7, &frame).expect("open"), b"payload");
        // Replay at another sequence position fails.
        assert!(
            keys.open(DIR_WORKER, 8, &frame).is_err(),
            "replay at another seq"
        );
        assert!(
            keys.open(DIR_WORKER, 6, &frame).is_err(),
            "replay at an old seq"
        );
        // Reflection: the same frame opened as controller traffic fails.
        assert!(
            keys.open(DIR_CONTROLLER, 7, &frame).is_err(),
            "reflected frame must fail"
        );
        // Tampering fails.
        let mut tampered = frame.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(
            keys.open(DIR_WORKER, 7, &tampered).is_err(),
            "tamper must fail"
        );
        assert!(
            keys.open(DIR_WORKER, 7, b"short").is_err(),
            "short frame must fail"
        );
    }

    #[test]
    fn session_key_binds_token_and_nonces() {
        let base = SessionKeys::derive("token", b"c", b"s");
        let frame = base.seal(DIR_WORKER, 0, b"x").expect("seal");
        let other_token = SessionKeys::derive("other", b"c", b"s");
        assert!(
            other_token.open(DIR_WORKER, 0, &frame).is_err(),
            "wrong token must fail"
        );
        let other_nonce = SessionKeys::derive("token", b"c2", b"s");
        assert!(
            other_nonce.open(DIR_WORKER, 0, &frame).is_err(),
            "nonce must bind"
        );
        // Same derivation must produce a working key again (deterministic).
        let again = SessionKeys::derive("token", b"c", b"s");
        assert_eq!(
            again.open(DIR_WORKER, 0, &frame).expect("deterministic"),
            b"x"
        );
    }

    #[test]
    fn auth_proof_never_contains_the_token_and_detects_wrong_tokens() {
        let proof = auth_proof("secret-token-value", "frame", "nonce-value");
        assert!(
            !proof.contains("secret-token-value"),
            "proof leaks the token"
        );
        assert_eq!(proof.len(), 64);
        assert!(proof_matches(
            "secret-token-value",
            "frame",
            "nonce-value",
            &proof
        ));
        // A wrong token, wrong worker or wrong nonce all fail.
        assert!(!proof_matches(
            "other-token",
            "frame",
            "nonce-value",
            &proof
        ));
        assert!(!proof_matches(
            "secret-token-value",
            "other",
            "nonce-value",
            &proof
        ));
        assert!(!proof_matches(
            "secret-token-value",
            "frame",
            "other",
            &proof
        ));
        // Nonces are distinct and safe.
        assert_ne!(session_nonce(), session_nonce());
        let nonce = session_nonce();
        assert!(!nonce.is_empty() && !nonce.contains('+') && !nonce.contains('/'));
    }

    #[test]
    fn random_bytes_returns_requested_length() {
        let bytes = random_bytes(32);
        assert_eq!(bytes.len(), 32);
        let again = random_bytes(32);
        assert_ne!(bytes, again, "nonces must not repeat");
    }

    #[test]
    fn outgoing_direction_classification() {
        assert!(!Msg::Run {
            attempt: "a".into(),
            verifier: "v".into(),
            digest: "d".into(),
            workload: "w".into(),
            baseline: "b".into(),
            gpu_seconds: 1,
            deadline: 2,
            file_max: 1,
            total_max: 2,
        }
        .from_worker());
        assert!(Msg::Beat {
            attempt: "a".into(),
            seq: 1,
            at: 2,
        }
        .from_worker());
    }
}
