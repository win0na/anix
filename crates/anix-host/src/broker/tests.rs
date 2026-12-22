use std::cell::Cell;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

use super::*;

// ---------------------------------------------------------------------------
// Doubles
// ---------------------------------------------------------------------------

struct FixedEntropy {
    next: u8,
}

impl FixedEntropy {
    fn new(start: u8) -> Self {
        FixedEntropy { next: start }
    }
}

impl Entropy for FixedEntropy {
    fn fill(&mut self, buffer: &mut [u8]) -> io::Result<()> {
        for byte in buffer {
            *byte = self.next;
            self.next = self.next.wrapping_add(1);
        }
        Ok(())
    }
}

struct FailingEntropy;

impl Entropy for FailingEntropy {
    fn fill(&mut self, _buffer: &mut [u8]) -> io::Result<()> {
        Err(io::Error::other("no entropy"))
    }
}

#[derive(Clone, Default)]
struct ManualClock(Rc<Cell<u64>>);

impl ManualClock {
    fn new(now: u64) -> Self {
        ManualClock(Rc::new(Cell::new(now)))
    }

    fn advance(&self, seconds: u64) {
        self.0.set(self.0.get() + seconds);
    }
}

impl Clock for ManualClock {
    fn now_unix(&self) -> u64 {
        self.0.get()
    }
}

fn key(id: &str) -> KeyId {
    KeyId::new(id).unwrap()
}

fn token(seed: u8) -> TokenId {
    TokenId::from_bytes([seed; capability::TOKEN_BYTES])
}

fn raw_frame(body: &[u8]) -> Vec<u8> {
    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(body);
    frame
}

fn temp_base(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("anix-host-broker-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

#[test]
fn issues_and_consumes_once() {
    let mut store = CapabilityStore::new();
    let issued = store
        .issue(
            token(1),
            Operation::Decrypt,
            Some("host-a".into()),
            1000,
            60,
        )
        .unwrap();
    assert_eq!(issued.expires_at(), 1060);
    assert_eq!(issued.capability().operation(), Operation::Decrypt);
    assert_eq!(issued.capability().scope(), Some("host-a"));
    assert_eq!(store.len(), 1);

    let consumed = store
        .consume(issued.token(), Operation::Decrypt, Some("host-a"), 1001)
        .unwrap();
    assert_eq!(consumed.operation(), Operation::Decrypt);
    assert!(store.is_empty());

    assert!(matches!(
        store.consume(issued.token(), Operation::Decrypt, Some("host-a"), 1002),
        Err(CapabilityError::UnknownToken)
    ));
}

#[test]
fn refuses_unknown_token() {
    let store = CapabilityStore::new();
    assert!(matches!(
        store.peek(&token(1), Operation::Decrypt, None, 10),
        Err(CapabilityError::UnknownToken)
    ));
}

#[test]
fn refuses_expired_token() {
    let mut store = CapabilityStore::new();
    let issued = store
        .issue(token(1), Operation::Decrypt, None, 1000, 60)
        .unwrap();
    assert!(store
        .peek(issued.token(), Operation::Decrypt, None, 1059)
        .is_ok());
    assert!(matches!(
        store.peek(issued.token(), Operation::Decrypt, None, 1060),
        Err(CapabilityError::ExpiredToken {
            expires_at: 1060,
            now: 1060
        })
    ));
    assert!(matches!(
        store.consume(issued.token(), Operation::Decrypt, None, 2000),
        Err(CapabilityError::ExpiredToken { .. })
    ));
}

#[test]
fn refuses_operation_mismatch_without_consuming() {
    let mut store = CapabilityStore::new();
    let issued = store
        .issue(token(1), Operation::Decrypt, None, 1000, 60)
        .unwrap();
    assert!(matches!(
        store.peek(issued.token(), Operation::SshSign, None, 1000),
        Err(CapabilityError::OperationMismatch {
            issued: Operation::Decrypt,
            requested: Operation::SshSign
        })
    ));
    // The mismatch did not burn the capability.
    assert!(store
        .consume(issued.token(), Operation::Decrypt, None, 1000)
        .is_ok());
}

#[test]
fn refuses_scope_mismatch_without_consuming() {
    let mut store = CapabilityStore::new();
    let issued = store
        .issue(
            token(1),
            Operation::Decrypt,
            Some("host-a".into()),
            1000,
            60,
        )
        .unwrap();

    for wrong in [None, Some("host-b")] {
        assert!(matches!(
            store.peek(issued.token(), Operation::Decrypt, wrong, 1000),
            Err(CapabilityError::ScopeMismatch)
        ));
    }
    assert!(store
        .consume(issued.token(), Operation::Decrypt, Some("host-a"), 1000)
        .is_ok());

    // Absence is a scope too: an unscoped capability does not match a scoped
    // request.
    let unscoped = store
        .issue(token(2), Operation::DeployAuth, None, 1000, 60)
        .unwrap();
    assert!(matches!(
        store.peek(
            unscoped.token(),
            Operation::DeployAuth,
            Some("host-a"),
            1000
        ),
        Err(CapabilityError::ScopeMismatch)
    ));
    assert!(store
        .consume(unscoped.token(), Operation::DeployAuth, None, 1000)
        .is_ok());
}

#[test]
fn rejects_invalid_ttl() {
    let mut store = CapabilityStore::new();
    for ttl in [0, MAX_TTL_SECS + 1, u64::MAX] {
        assert!(matches!(
            store.issue(token(1), Operation::Decrypt, None, 0, ttl),
            Err(CapabilityError::InvalidTtl { .. })
        ));
    }
    assert!(store.is_empty());
}

#[test]
fn rejects_invalid_scope() {
    let mut store = CapabilityStore::new();
    let long = "a".repeat(capability::MAX_SCOPE_BYTES + 1);
    for scope in ["", long.as_str(), "host\ninjection"] {
        assert!(matches!(
            store.issue(token(1), Operation::Decrypt, Some(scope.into()), 0, 60),
            Err(CapabilityError::InvalidScope)
        ));
    }
}

#[test]
fn rejects_duplicate_token() {
    let mut store = CapabilityStore::new();
    store
        .issue(token(1), Operation::Decrypt, None, 0, 60)
        .unwrap();
    assert!(matches!(
        store.issue(token(1), Operation::SshSign, None, 0, 60),
        Err(CapabilityError::DuplicateToken)
    ));
}

#[test]
fn prunes_expired() {
    let mut store = CapabilityStore::new();
    store
        .issue(token(1), Operation::Decrypt, None, 0, 10)
        .unwrap();
    store
        .issue(token(2), Operation::SshSign, None, 0, 100)
        .unwrap();
    assert_eq!(store.prune_expired(10), 1);
    assert_eq!(store.len(), 1);
}

#[test]
fn token_debug_and_display_are_redacted() {
    let token = token(0xab);
    let raw = hex_encode(token.as_bytes());
    for rendered in [format!("{token:?}"), format!("{token}")] {
        assert!(!rendered.contains(&raw), "{rendered}");
        assert!(rendered.contains("cap-"), "{rendered}");
        assert!(rendered.len() < 32, "{rendered}");
    }
}

#[test]
fn token_reference_does_not_reveal_raw_prefix() {
    // Two tokens that share their first bytes must not share a reference,
    // because the reference is a digest, not a raw prefix.
    let mut first = [0u8; capability::TOKEN_BYTES];
    let mut second = [0u8; capability::TOKEN_BYTES];
    first[0] = 7;
    second[0] = 7;
    second[31] = 9;
    let first = TokenId::from_bytes(first);
    let second = TokenId::from_bytes(second);
    assert_ne!(first.reference(), second.reference());
}

#[test]
fn host_entropy_produces_distinct_tokens() {
    let mut entropy = OsEntropy;
    let first = TokenId::generate(&mut entropy).unwrap();
    let second = TokenId::generate(&mut entropy).unwrap();
    assert_ne!(first, second);
    assert_ne!(first.as_bytes(), &[0u8; capability::TOKEN_BYTES]);
}

// ---------------------------------------------------------------------------
// Backend
// ---------------------------------------------------------------------------

#[test]
fn memory_backend_decrypts_scripted_ciphertext() {
    let id = key("device-age");
    let mut backend = MemoryKeyBackend::new();
    backend.insert_age_key(id.clone(), "age1device", b"age-private".to_vec());
    assert!(backend.expect_decrypt(&id, b"ciphertext".to_vec(), b"plaintext".to_vec()));

    let secret = backend.decrypt_age(&id, b"ciphertext").unwrap();
    assert_eq!(secret.expose(), b"plaintext");
    assert_eq!(secret.len(), 9);

    assert!(matches!(
        backend.decrypt_age(&id, b"other"),
        Err(BackendError::DecryptFailed)
    ));
    assert!(matches!(
        backend.decrypt_age(&key("missing"), b"ciphertext"),
        Err(BackendError::UnknownKey)
    ));
}

#[test]
fn memory_backend_signs_deterministically() {
    let id = key("device-ssh");
    let mut backend = MemoryKeyBackend::new();
    backend.insert_ssh_key(id.clone(), "ssh-p256 AAAA", b"ssh-private".to_vec());

    let first = backend.ssh_sign(&id, b"commit").unwrap();
    let second = backend.ssh_sign(&id, b"commit").unwrap();
    let other = backend.ssh_sign(&id, b"other").unwrap();
    assert_eq!(first, second);
    assert_ne!(first, other);
    assert!(first.as_bytes().starts_with(b"memory-signature:"));
}

#[test]
fn memory_backend_checks_key_kind() {
    let age = key("device-age");
    let ssh = key("device-ssh");
    let mut backend = MemoryKeyBackend::new();
    backend.insert_age_key(age.clone(), "age1device", b"age-private".to_vec());
    backend.insert_ssh_key(ssh.clone(), "ssh-p256 AAAA", b"ssh-private".to_vec());

    assert!(matches!(
        backend.decrypt_age(&ssh, b"ciphertext"),
        Err(BackendError::WrongKeyKind {
            expected: KeyKind::AgeX25519,
            found: KeyKind::SshP256
        })
    ));
    assert_eq!(
        backend.ssh_sign(&age, b"data"),
        Err(BackendError::WrongKeyKind {
            expected: KeyKind::SshP256,
            found: KeyKind::AgeX25519
        })
    );
}

#[test]
fn memory_backend_exposes_only_public_keys() {
    let id = key("device-age");
    let mut backend = MemoryKeyBackend::new();
    backend.insert_age_key(id.clone(), "age1device", b"private-marker".to_vec());

    let public = backend.public_key(&id).unwrap();
    assert_eq!(public.encoded, "age1device");
    assert_eq!(public.kind, KeyKind::AgeX25519);
    assert_eq!(public.key_id, id);

    let debug = format!("{backend:?}");
    assert!(!debug.contains("private-marker"), "{debug}");
    assert!(debug.contains("device-age"), "{debug}");
}

#[test]
fn secret_bytes_redact_and_release() {
    let secret = SecretBytes::new(b"hunter2".to_vec());
    assert!(!format!("{secret:?}").contains("hunter2"));
    assert_eq!(secret.expose(), b"hunter2");
    assert_eq!(secret.into_inner(), b"hunter2".to_vec());
}

#[test]
fn signature_debug_hides_bytes() {
    let signature = Signature::new(b"raw-signature".to_vec());
    assert!(!format!("{signature:?}").contains("raw-signature"));
    assert_eq!(signature.as_bytes(), b"raw-signature");
}

#[test]
fn key_id_validation() {
    assert!(KeyId::new("").is_err());
    assert!(KeyId::new("a".repeat(backend::MAX_KEY_ID_BYTES + 1)).is_err());
    assert!(KeyId::new("bad key").is_err());
    assert!(KeyId::new("key\n").is_err());
    for good in ["device-age", "ssh:p256", "key_1.2@host"] {
        assert_eq!(KeyId::new(good).unwrap().as_str(), good);
    }
}

// ---------------------------------------------------------------------------
// Approval
// ---------------------------------------------------------------------------

#[test]
fn recording_approval_approves_and_records() {
    let mut approval = RecordingApproval::approving();
    let request = ApprovalRequest {
        operation: Operation::Decrypt,
        scope: Some("host-a".into()),
        key: key("device-age"),
        capability: token(1).reference(),
    };
    assert_eq!(approval.approve(&request), ApprovalDecision::Approved);
    assert_eq!(approval.call_count(), 1);
    assert_eq!(approval.calls()[0], request);
}

#[test]
fn recording_approval_denies_and_can_change() {
    let mut approval = RecordingApproval::denying();
    let request = ApprovalRequest {
        operation: Operation::GitSign,
        scope: None,
        key: key("device-ssh"),
        capability: token(2).reference(),
    };
    assert_eq!(approval.approve(&request), ApprovalDecision::Denied);
    approval.set_decision(ApprovalDecision::Approved);
    assert_eq!(approval.approve(&request), ApprovalDecision::Approved);
    assert_eq!(approval.call_count(), 2);
}

// ---------------------------------------------------------------------------
// Protocol
// ---------------------------------------------------------------------------

fn sample_request(scope: Option<&str>) -> Request {
    Request {
        operation: Operation::Decrypt,
        token: token(3),
        scope: scope.map(str::to_string),
        key: key("device-age"),
        payload: b"ciphertext".to_vec(),
    }
}

#[test]
fn request_round_trips() {
    for scope in [None, Some("host-a")] {
        let request = sample_request(scope);
        let frame = request.encode().unwrap();
        assert_eq!(Request::decode(&frame).unwrap(), request);
    }
}

#[test]
fn response_round_trips() {
    for response in [
        Response::Ok(b"plaintext".to_vec()),
        Response::Ok(Vec::new()),
        Response::Error(BrokerError::Denied),
        Response::Error(BrokerError::Internal),
    ] {
        let frame = response.encode().unwrap();
        assert_eq!(Response::decode(&frame).unwrap(), response);
    }
}

#[test]
fn stream_round_trips() {
    let request = sample_request(Some("host-a"));
    let mut bytes = Vec::new();
    request.write_to(&mut bytes).unwrap();
    let mut cursor = io::Cursor::new(bytes);
    assert_eq!(Request::read_from(&mut cursor).unwrap(), request);

    let response = Response::Ok(b"result".to_vec());
    let mut bytes = Vec::new();
    response.write_to(&mut bytes).unwrap();
    let mut cursor = io::Cursor::new(bytes);
    assert_eq!(Response::read_from(&mut cursor).unwrap(), response);
}

#[test]
fn stream_reports_clean_close() {
    let mut cursor = io::Cursor::new(Vec::new());
    assert!(matches!(
        Request::read_from(&mut cursor),
        Err(ProtocolError::Closed)
    ));
}

#[test]
fn rejects_truncated_frames() {
    let frame = sample_request(None).encode().unwrap();
    for cut in 0..frame.len() {
        assert!(Request::decode(&frame[..cut]).is_err(), "cut {cut}");
    }
}

#[test]
fn rejects_oversized_frame_before_allocating() {
    let frame = raw_frame(&[]);
    let mut oversized = (protocol::MAX_FRAME_BYTES as u32 + 1)
        .to_be_bytes()
        .to_vec();
    oversized.extend_from_slice(&frame[4..]);
    assert!(matches!(
        Request::decode(&oversized),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
}

#[test]
fn rejects_trailing_bytes() {
    let mut frame = sample_request(None).encode().unwrap();
    frame.push(0);
    assert!(matches!(
        Request::decode(&frame),
        Err(ProtocolError::TrailingBytes)
    ));
}

#[test]
fn rejects_unsupported_version() {
    let mut frame = sample_request(None).encode().unwrap();
    frame[4] = 99;
    assert!(matches!(
        Request::decode(&frame),
        Err(ProtocolError::UnsupportedVersion { version: 99 })
    ));
}

#[test]
fn rejects_wrong_message_kind() {
    let request = sample_request(None).encode().unwrap();
    assert!(matches!(
        Response::decode(&request),
        Err(ProtocolError::UnexpectedMessageKind { kind: 1 })
    ));
    let response = Response::Ok(Vec::new()).encode().unwrap();
    assert!(matches!(
        Request::decode(&response),
        Err(ProtocolError::UnexpectedMessageKind { kind: 2 })
    ));
}

#[test]
fn rejects_unknown_operation() {
    let mut body = vec![protocol::PROTOCOL_VERSION, 1, 99];
    body.extend_from_slice(&[0u8; capability::TOKEN_BYTES]);
    body.extend_from_slice(&[0, 0]);
    body.extend_from_slice(&[1, 0, b'k']);
    body.extend_from_slice(&[0, 0, 0, 0]);
    assert!(matches!(
        Request::decode(&raw_frame(&body)),
        Err(ProtocolError::UnknownOperation { code: 99 })
    ));
}

#[test]
fn rejects_unknown_error_code() {
    let body = [protocol::PROTOCOL_VERSION, 2, 1, 0x03, 0xe7];
    assert!(matches!(
        Response::decode(&raw_frame(&body)),
        Err(ProtocolError::UnknownErrorCode { code: 999 })
    ));
}

#[test]
fn rejects_invalid_utf8_and_invalid_fields() {
    let mut body = vec![protocol::PROTOCOL_VERSION, 1, 1];
    body.extend_from_slice(&[0u8; capability::TOKEN_BYTES]);
    body.extend_from_slice(&[0, 1, 0xff]);
    body.extend_from_slice(&[0, 1, b'k']);
    body.extend_from_slice(&[0, 0, 0, 0]);
    assert!(matches!(
        Request::decode(&raw_frame(&body)),
        Err(ProtocolError::InvalidUtf8 { field: "scope" })
    ));

    let mut body = vec![protocol::PROTOCOL_VERSION, 1, 1];
    body.extend_from_slice(&[0u8; capability::TOKEN_BYTES]);
    body.extend_from_slice(&[0, 0]);
    body.extend_from_slice(&[0, 1, b' ']);
    body.extend_from_slice(&[0, 0, 0, 0]);
    assert!(matches!(
        Request::decode(&raw_frame(&body)),
        Err(ProtocolError::InvalidField { field: "key" })
    ));
}

#[test]
fn rejects_oversized_field_lengths() {
    let mut body = vec![protocol::PROTOCOL_VERSION, 1, 1];
    body.extend_from_slice(&[0u8; capability::TOKEN_BYTES]);
    body.extend_from_slice(&(u16::MAX).to_be_bytes());
    assert!(matches!(
        Request::decode(&raw_frame(&body)),
        Err(ProtocolError::FieldTooLong { field: "scope" })
    ));
}

#[test]
fn debug_redacts_token_and_payload() {
    let request = sample_request(None);
    let debug = format!("{request:?}");
    assert!(!debug.contains(&hex_encode(request.token.as_bytes())));
    assert!(!debug.contains("ciphertext"));
    assert!(debug.contains("payload_len: 10"));

    let response = Response::Ok(b"plaintext".to_vec());
    assert!(!format!("{response:?}").contains("plaintext"));
}

#[test]
fn arbitrary_bytes_never_panic() {
    let valid = sample_request(Some("scope")).encode().unwrap();
    for length in 0..=valid.len() {
        let _ = Request::decode(&valid[..length]);
        let _ = Response::decode(&valid[..length]);
    }
    for byte in 0..=255u8 {
        let _ = Request::decode(&[byte]);
        let _ = Request::decode(&[byte; 4]);
        let _ = Response::decode(&[byte; 8]);
    }
    // Every 16-bit length prefix with no body.
    for length in [0u16, 1, 2, 3, 4, 5, 255, 256, 4096, u16::MAX] {
        let _ = Request::decode(&length.to_be_bytes());
    }
}

// ---------------------------------------------------------------------------
// Activation values
// ---------------------------------------------------------------------------

#[test]
fn writes_private_files_and_removes_on_drop() {
    use std::os::unix::fs::PermissionsExt;

    let base = temp_base("activation-drop");
    let root;
    {
        let values =
            ActivationValues::write(&base, &[("token", b"secret-value"), ("ssh", b"signature")])
                .unwrap();
        root = values.root().to_path_buf();
        let metadata = fs::metadata(&root).unwrap();
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            activation::DIRECTORY_MODE
        );
        for (name, expected) in [("token", b"secret-value" as &[u8]), ("ssh", b"signature")] {
            let path = values.path(name).unwrap();
            assert_eq!(fs::read(path).unwrap(), expected);
            let metadata = fs::metadata(path).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, activation::FILE_MODE);
        }
        assert!(values.path("missing").is_none());
        assert_eq!(values.entries().len(), 2);
    }
    assert!(!root.exists(), "{} survived drop", root.display());
    fs::remove_dir(&base).unwrap();
}

#[test]
fn removes_everything_on_error() {
    let base = temp_base("activation-error");
    let result = ActivationValues::write(&base, &[("good", b"1"), ("bad/name", b"2")]);
    assert!(matches!(result, Err(ActivationError::InvalidName(_))));
    assert_eq!(fs::read_dir(&base).unwrap().count(), 0);

    let result = ActivationValues::write(&base, &[("same", b"1"), ("same", b"2")]);
    assert!(matches!(result, Err(ActivationError::DuplicateName(_))));
    assert_eq!(fs::read_dir(&base).unwrap().count(), 0);
    fs::remove_dir(&base).unwrap();
}

#[test]
fn rejects_bad_names_and_base() {
    let base = temp_base("activation-names");
    for name in ["", ".", "..", "a/b", "a\nb"] {
        assert!(
            ActivationValues::write(&base, &[(name, b"1")]).is_err(),
            "{name:?}"
        );
    }
    assert_eq!(fs::read_dir(&base).unwrap().count(), 0);
    fs::remove_dir(&base).unwrap();

    let missing = std::env::temp_dir().join("anix-host-broker-does-not-exist");
    let _ = fs::remove_dir_all(&missing);
    assert!(matches!(
        ActivationValues::write(&missing, &[("a", b"1")]),
        Err(ActivationError::NotADirectory(_))
    ));
}

#[test]
fn remove_reports_success() {
    let base = temp_base("activation-remove");
    let values = ActivationValues::write(&base, &[("a", b"1")]).unwrap();
    let root = values.root().to_path_buf();
    values.remove().unwrap();
    assert!(!root.exists());
    fs::remove_dir(&base).unwrap();
}

// ---------------------------------------------------------------------------
// Audit
// ---------------------------------------------------------------------------

#[test]
fn audit_record_serializes_without_secrets() {
    let raw = token(0xcd);
    let record = AuditRecord::success(Operation::Decrypt, raw.reference(), 1234);
    let json = record.to_json().unwrap();
    assert!(json.contains("\"operation\":\"decrypt\""), "{json}");
    assert!(json.contains("\"result\":\"success\""), "{json}");
    assert!(json.contains("\"timestamp\":1234"), "{json}");
    assert!(json.contains("cap-"), "{json}");
    assert!(!json.contains(&hex_encode(raw.as_bytes())), "{json}");
}

#[test]
fn audit_failure_serializes_typed_error() {
    let record = AuditRecord::failure(
        Operation::SshSign,
        token(4).reference(),
        BrokerError::Denied,
        7,
    );
    let json = record.to_json().unwrap();
    assert!(json.contains("\"result\":\"failure\""), "{json}");
    assert!(json.contains("\"error\":\"denied\""), "{json}");
}

#[test]
fn audit_log_serializes_json_lines() {
    let mut log = AuditLog::new();
    log.push(AuditRecord::success(
        Operation::Decrypt,
        token(1).reference(),
        1,
    ));
    log.push(AuditRecord::failure(
        Operation::GitSign,
        token(2).reference(),
        BrokerError::UnknownKey,
        2,
    ));
    let json = log.to_json_lines().unwrap();
    assert_eq!(json.lines().count(), 2);
    assert!(json
        .lines()
        .all(|line| line.starts_with('{') && line.ends_with('}')));
    assert_eq!(log.drain().len(), 2);
    assert!(log.is_empty());
}

// ---------------------------------------------------------------------------
// Broker
// ---------------------------------------------------------------------------

struct Harness {
    broker: Broker<MemoryKeyBackend, RecordingApproval>,
    clock: ManualClock,
}

fn harness(now: u64, decision: ApprovalDecision) -> Harness {
    let mut backend = MemoryKeyBackend::new();
    backend.insert_age_key(
        key("device-age"),
        "age1device",
        b"private-age-marker".to_vec(),
    );
    backend.expect_decrypt(
        &key("device-age"),
        b"ciphertext".to_vec(),
        b"plaintext-secret".to_vec(),
    );
    backend.insert_ssh_key(
        key("device-ssh"),
        "ecdsa-sha2-nistp256 AAAA device",
        b"private-ssh-marker".to_vec(),
    );
    let clock = ManualClock::new(now);
    let approval = match decision {
        ApprovalDecision::Approved => RecordingApproval::approving(),
        ApprovalDecision::Denied => RecordingApproval::denying(),
    };
    Harness {
        broker: Broker::with_sources(
            backend,
            approval,
            Box::new(clock.clone()),
            Box::new(FixedEntropy::new(1)),
        ),
        clock,
    }
}

fn decrypt_request(token: &TokenId, scope: Option<&str>) -> Request {
    Request {
        operation: Operation::Decrypt,
        token: token.clone(),
        scope: scope.map(str::to_string),
        key: key("device-age"),
        payload: b"ciphertext".to_vec(),
    }
}

fn sign_request(token: &TokenId, scope: Option<&str>) -> Request {
    Request {
        operation: Operation::SshSign,
        token: token.clone(),
        scope: scope.map(str::to_string),
        key: key("device-ssh"),
        payload: b"commit-data".to_vec(),
    }
}

#[test]
fn broker_decrypts_and_audits() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    let issued = harness
        .broker
        .issue_capability(Operation::Decrypt, Some("host-a".into()), 60)
        .unwrap();
    let response = harness
        .broker
        .handle(decrypt_request(issued.token(), Some("host-a")));
    assert_eq!(response, Response::Ok(b"plaintext-secret".to_vec()));
    assert_eq!(harness.broker.approval().call_count(), 1);
    assert_eq!(harness.broker.pending_capabilities(), 0);

    let records = harness.broker.audit();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].operation, Operation::Decrypt);
    assert_eq!(records[0].outcome, AuditOutcome::Success);
    assert_eq!(records[0].timestamp, 1000);
    assert_eq!(records[0].token, issued.token().reference());
}

#[test]
fn broker_refuses_replayed_capability() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    let issued = harness
        .broker
        .issue_capability(Operation::Decrypt, None, 60)
        .unwrap();
    let request = decrypt_request(issued.token(), None);
    assert!(matches!(
        harness.broker.handle(request.clone()),
        Response::Ok(_)
    ));
    assert_eq!(
        harness.broker.handle(request),
        Response::Error(BrokerError::UnknownToken)
    );
    assert_eq!(harness.broker.approval().call_count(), 1);
    assert_eq!(harness.broker.audit().len(), 2);
    assert_eq!(
        harness.broker.audit()[1].outcome,
        AuditOutcome::Failure {
            error: BrokerError::UnknownToken
        }
    );
}

#[test]
fn broker_refuses_expired_capability() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    let issued = harness
        .broker
        .issue_capability(Operation::Decrypt, None, 60)
        .unwrap();
    harness.clock.advance(60);
    assert_eq!(
        harness.broker.handle(decrypt_request(issued.token(), None)),
        Response::Error(BrokerError::ExpiredToken)
    );
    assert_eq!(harness.broker.approval().call_count(), 0);
}

#[test]
fn broker_refuses_operation_mismatch_and_keeps_capability() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    let issued = harness
        .broker
        .issue_capability(Operation::Decrypt, None, 60)
        .unwrap();
    assert_eq!(
        harness.broker.handle(sign_request(issued.token(), None)),
        Response::Error(BrokerError::OperationMismatch)
    );
    assert_eq!(harness.broker.approval().call_count(), 0);
    assert!(matches!(
        harness.broker.handle(decrypt_request(issued.token(), None)),
        Response::Ok(_)
    ));
}

#[test]
fn broker_refuses_scope_mismatch_and_keeps_capability() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    let issued = harness
        .broker
        .issue_capability(Operation::Decrypt, Some("host-a".into()), 60)
        .unwrap();
    assert_eq!(
        harness
            .broker
            .handle(decrypt_request(issued.token(), Some("host-b"))),
        Response::Error(BrokerError::ScopeMismatch)
    );
    assert_eq!(harness.broker.approval().call_count(), 0);
    assert!(matches!(
        harness
            .broker
            .handle(decrypt_request(issued.token(), Some("host-a"))),
        Response::Ok(_)
    ));
}

#[test]
fn broker_refuses_unknown_token() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    assert_eq!(
        harness.broker.handle(decrypt_request(&token(9), None)),
        Response::Error(BrokerError::UnknownToken)
    );
    assert_eq!(harness.broker.approval().call_count(), 0);
    assert_eq!(harness.broker.audit().len(), 1);
}

#[test]
fn broker_denial_does_not_consume_capability() {
    let mut harness = harness(1000, ApprovalDecision::Denied);
    let issued = harness
        .broker
        .issue_capability(Operation::Decrypt, None, 60)
        .unwrap();
    assert_eq!(
        harness.broker.handle(decrypt_request(issued.token(), None)),
        Response::Error(BrokerError::Denied)
    );
    assert_eq!(harness.broker.approval().call_count(), 1);
    assert_eq!(harness.broker.pending_capabilities(), 1);

    harness
        .broker
        .approval_mut()
        .set_decision(ApprovalDecision::Approved);
    assert!(matches!(
        harness.broker.handle(decrypt_request(issued.token(), None)),
        Response::Ok(_)
    ));
    assert_eq!(harness.broker.approval().call_count(), 2);
}

#[test]
fn broker_backend_failure_consumes_capability() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    let issued = harness
        .broker
        .issue_capability(Operation::Decrypt, None, 60)
        .unwrap();
    let mut request = decrypt_request(issued.token(), None);
    request.key = key("missing");
    assert_eq!(
        harness.broker.handle(request.clone()),
        Response::Error(BrokerError::UnknownKey)
    );
    assert_eq!(
        harness.broker.handle(request),
        Response::Error(BrokerError::UnknownToken)
    );
    assert_eq!(harness.broker.approval().call_count(), 1);
}

#[test]
fn broker_approval_sees_only_redacted_metadata() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    let issued = harness
        .broker
        .issue_capability(Operation::SshSign, Some("host-a".into()), 60)
        .unwrap();
    harness
        .broker
        .handle(sign_request(issued.token(), Some("host-a")));

    let call = &harness.broker.approval().calls()[0];
    assert_eq!(call.operation, Operation::SshSign);
    assert_eq!(call.scope.as_deref(), Some("host-a"));
    assert_eq!(call.key, key("device-ssh"));
    assert!(!format!("{:?}", call).contains(&hex_encode(issued.token().as_bytes())));
}

#[test]
fn broker_signs_for_every_signing_operation() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    for operation in [
        Operation::SshSign,
        Operation::GitSign,
        Operation::DeployAuth,
    ] {
        let issued = harness
            .broker
            .issue_capability(operation, None, 60)
            .unwrap();
        let request = Request {
            operation,
            token: issued.token().clone(),
            scope: None,
            key: key("device-ssh"),
            payload: b"data".to_vec(),
        };
        match harness.broker.handle(request) {
            Response::Ok(signature) => {
                assert!(signature.starts_with(b"memory-signature:"), "{operation:?}")
            }
            other => panic!("{operation:?}: {other:?}"),
        }
    }
}

#[test]
fn broker_public_key_needs_no_capability() {
    let harness = harness(1000, ApprovalDecision::Approved);
    let public = harness.broker.public_key(&key("device-age")).unwrap();
    assert_eq!(public.encoded, "age1device");
    assert_eq!(
        harness.broker.public_key(&key("missing")),
        Err(BackendError::UnknownKey)
    );
}

#[test]
fn broker_entropy_failure_is_reported() {
    let mut broker = Broker::with_sources(
        MemoryKeyBackend::new(),
        RecordingApproval::approving(),
        Box::new(ManualClock::new(0)),
        Box::new(FailingEntropy),
    );
    assert!(matches!(
        broker.issue_capability(Operation::Decrypt, None, 60),
        Err(CapabilityError::Entropy(_))
    ));
}

#[test]
fn broker_debug_has_no_secrets() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    let issued = harness
        .broker
        .issue_capability(Operation::Decrypt, None, 60)
        .unwrap();
    harness.broker.handle(decrypt_request(issued.token(), None));
    let debug = format!("{:?}", harness.broker);
    for secret in [
        "private-age-marker",
        "private-ssh-marker",
        "plaintext-secret",
        &hex_encode(issued.token().as_bytes()),
    ] {
        assert!(!debug.contains(secret), "{debug}");
    }
}

#[test]
fn broker_audit_json_has_no_secrets() {
    let mut harness = harness(1000, ApprovalDecision::Approved);
    let decrypt = harness
        .broker
        .issue_capability(Operation::Decrypt, None, 60)
        .unwrap();
    harness
        .broker
        .handle(decrypt_request(decrypt.token(), None));
    let sign = harness
        .broker
        .issue_capability(Operation::SshSign, None, 60)
        .unwrap();
    harness.broker.handle(sign_request(sign.token(), None));

    let mut log = AuditLog::new();
    for record in harness.broker.drain_audit() {
        log.push(record);
    }
    let json = log.to_json_lines().unwrap();
    assert_eq!(json.lines().count(), 2);
    for secret in [
        "plaintext-secret",
        "memory-signature",
        "private-age-marker",
        "private-ssh-marker",
        &hex_encode(decrypt.token().as_bytes()),
        &hex_encode(sign.token().as_bytes()),
    ] {
        assert!(!json.contains(secret), "{json}");
    }
    assert!(json.contains("cap-"), "{json}");
    assert!(json.contains("\"operation\":\"ssh_sign\""), "{json}");
}
