//! The guest socket protocol.
//!
//! Every message is one frame: a big-endian `u32` payload length followed by
//! the payload. The payload starts with a version byte and a message kind
//! byte. Version 1 request payloads carry the operation, the 32-byte token,
//! an optional UTF-8 scope, a UTF-8 key identifier, and opaque payload bytes.
//! Responses carry either the result bytes or a typed [`BrokerError`] code.
//!
//! Decoding is total: every malformed input (short frame, oversized length,
//! wrong version, wrong message kind, bad UTF-8, bad key identifier, unknown
//! operation or error code, trailing bytes) returns a [`ProtocolError`]. The
//! length prefix is checked against [`MAX_FRAME_BYTES`] before allocation.

use std::fmt;
use std::io::{Read, Write};
use std::str;

use crate::broker::backend::{BackendError, KeyId, MAX_KEY_ID_BYTES};
use crate::broker::capability::{
    check_scope, CapabilityError, Operation, TokenId, MAX_SCOPE_BYTES, TOKEN_BYTES,
};

/// The protocol version this crate speaks.
pub const PROTOCOL_VERSION: u8 = 1;
/// The largest frame payload, 64 KiB.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

const KIND_REQUEST: u8 = 1;
const KIND_RESPONSE: u8 = 2;
const STATUS_OK: u8 = 0;
const STATUS_ERROR: u8 = 1;

/// One broker request from the guest.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    /// The operation to perform.
    pub operation: Operation,
    /// The single-use capability.
    pub token: TokenId,
    /// The scope the capability is bound to.
    pub scope: Option<String>,
    /// The key the operation uses.
    pub key: KeyId,
    /// Operation input: an age ciphertext, or data to sign.
    pub payload: Vec<u8>,
}

/// One broker response.
#[derive(Clone, PartialEq, Eq)]
pub enum Response {
    /// The operation result: plaintext for decryption, a signature for
    /// signing.
    Ok(Vec<u8>),
    /// A typed failure.
    Error(BrokerError),
}

/// A broker failure with a stable wire code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerError {
    /// The capability is unknown or already used.
    UnknownToken,
    /// The capability expired.
    ExpiredToken,
    /// The capability is bound to another operation.
    OperationMismatch,
    /// The capability is bound to another scope.
    ScopeMismatch,
    /// The native approval gate denied the operation.
    Denied,
    /// The key is unknown.
    UnknownKey,
    /// The key is the wrong kind for the operation.
    WrongKeyKind,
    /// The ciphertext did not decrypt.
    DecryptFailed,
    /// The signature failed.
    SignFailed,
    /// An internal failure that should not reach the guest.
    Internal,
}

impl BrokerError {
    /// The stable wire code.
    pub fn code(self) -> u16 {
        match self {
            BrokerError::UnknownToken => 1,
            BrokerError::ExpiredToken => 2,
            BrokerError::OperationMismatch => 3,
            BrokerError::ScopeMismatch => 4,
            BrokerError::Denied => 5,
            BrokerError::UnknownKey => 6,
            BrokerError::WrongKeyKind => 7,
            BrokerError::DecryptFailed => 8,
            BrokerError::SignFailed => 9,
            BrokerError::Internal => 10,
        }
    }

    /// The error for a wire code, if the code is known.
    pub fn from_code(code: u16) -> Option<Self> {
        match code {
            1 => Some(BrokerError::UnknownToken),
            2 => Some(BrokerError::ExpiredToken),
            3 => Some(BrokerError::OperationMismatch),
            4 => Some(BrokerError::ScopeMismatch),
            5 => Some(BrokerError::Denied),
            6 => Some(BrokerError::UnknownKey),
            7 => Some(BrokerError::WrongKeyKind),
            8 => Some(BrokerError::DecryptFailed),
            9 => Some(BrokerError::SignFailed),
            10 => Some(BrokerError::Internal),
            _ => None,
        }
    }

    /// The stable snake-case name used in audit records.
    pub fn as_str(self) -> &'static str {
        match self {
            BrokerError::UnknownToken => "unknown_token",
            BrokerError::ExpiredToken => "expired_token",
            BrokerError::OperationMismatch => "operation_mismatch",
            BrokerError::ScopeMismatch => "scope_mismatch",
            BrokerError::Denied => "denied",
            BrokerError::UnknownKey => "unknown_key",
            BrokerError::WrongKeyKind => "wrong_key_kind",
            BrokerError::DecryptFailed => "decrypt_failed",
            BrokerError::SignFailed => "sign_failed",
            BrokerError::Internal => "internal",
        }
    }
}

impl fmt::Display for BrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            BrokerError::UnknownToken => "the capability is unknown or already used",
            BrokerError::ExpiredToken => "the capability expired",
            BrokerError::OperationMismatch => "the capability is for another operation",
            BrokerError::ScopeMismatch => "the capability is for another scope",
            BrokerError::Denied => "the operation was denied",
            BrokerError::UnknownKey => "the key is unknown",
            BrokerError::WrongKeyKind => "the key is the wrong kind",
            BrokerError::DecryptFailed => "the ciphertext did not decrypt",
            BrokerError::SignFailed => "the signature failed",
            BrokerError::Internal => "an internal broker error",
        };
        f.write_str(message)
    }
}

impl std::error::Error for BrokerError {}

impl From<CapabilityError> for BrokerError {
    fn from(error: CapabilityError) -> Self {
        match error {
            CapabilityError::UnknownToken => BrokerError::UnknownToken,
            CapabilityError::ExpiredToken { .. } => BrokerError::ExpiredToken,
            CapabilityError::OperationMismatch { .. } => BrokerError::OperationMismatch,
            CapabilityError::ScopeMismatch => BrokerError::ScopeMismatch,
            // These only come from issuing, never from the request path.
            CapabilityError::InvalidTtl { .. }
            | CapabilityError::InvalidScope
            | CapabilityError::DuplicateToken
            | CapabilityError::Entropy(_) => BrokerError::Internal,
        }
    }
}

impl From<BackendError> for BrokerError {
    fn from(error: BackendError) -> Self {
        match error {
            BackendError::UnknownKey => BrokerError::UnknownKey,
            BackendError::WrongKeyKind { .. } => BrokerError::WrongKeyKind,
            BackendError::DecryptFailed => BrokerError::DecryptFailed,
            BackendError::SignFailed => BrokerError::SignFailed,
        }
    }
}

/// A malformed frame or stream failure.
#[derive(Debug)]
pub enum ProtocolError {
    /// The peer closed the stream between frames.
    Closed,
    /// The underlying stream failed.
    Io(std::io::Error),
    /// The frame ended before its declared fields did.
    Truncated,
    /// The frame has bytes after its declared fields.
    TrailingBytes,
    /// The declared frame length exceeds [`MAX_FRAME_BYTES`].
    FrameTooLarge {
        /// The declared length.
        length: u32,
    },
    /// The payload version is not [`PROTOCOL_VERSION`].
    UnsupportedVersion {
        /// The version found.
        version: u8,
    },
    /// The message kind is neither request nor response.
    UnexpectedMessageKind {
        /// The kind found.
        kind: u8,
    },
    /// The operation code is unknown.
    UnknownOperation {
        /// The code found.
        code: u8,
    },
    /// The error code is unknown.
    UnknownErrorCode {
        /// The code found.
        code: u16,
    },
    /// A field is empty, has forbidden characters, or is otherwise invalid.
    InvalidField {
        /// The field name.
        field: &'static str,
    },
    /// A field is not UTF-8.
    InvalidUtf8 {
        /// The field name.
        field: &'static str,
    },
    /// A field is longer than its limit.
    FieldTooLong {
        /// The field name.
        field: &'static str,
    },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProtocolError::Closed => write!(f, "the connection closed"),
            ProtocolError::Io(error) => write!(f, "stream error: {error}"),
            ProtocolError::Truncated => write!(f, "the frame is truncated"),
            ProtocolError::TrailingBytes => write!(f, "the frame has trailing bytes"),
            ProtocolError::FrameTooLarge { length } => write!(
                f,
                "the frame declares {length} bytes, the limit is {MAX_FRAME_BYTES}"
            ),
            ProtocolError::UnsupportedVersion { version } => {
                write!(f, "protocol version {version} is not supported")
            }
            ProtocolError::UnexpectedMessageKind { kind } => {
                write!(f, "message kind {kind} is not expected here")
            }
            ProtocolError::UnknownOperation { code } => {
                write!(f, "operation code {code} is unknown")
            }
            ProtocolError::UnknownErrorCode { code } => {
                write!(f, "broker error code {code} is unknown")
            }
            ProtocolError::InvalidField { field } => write!(f, "the {field} field is invalid"),
            ProtocolError::InvalidUtf8 { field } => {
                write!(f, "the {field} field is not UTF-8")
            }
            ProtocolError::FieldTooLong { field } => {
                write!(f, "the {field} field is too long")
            }
        }
    }
}

impl std::error::Error for ProtocolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProtocolError::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl Request {
    /// Encode the request as one complete frame.
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        if let Some(scope) = &self.scope {
            check_scope(scope).map_err(|_| ProtocolError::InvalidField { field: "scope" })?;
        }
        let scope = self.scope.as_deref().unwrap_or("");
        let key = self.key.as_str();

        let mut body = Vec::with_capacity(
            2 + 1 + TOKEN_BYTES + 4 + scope.len() + key.len() + 4 + self.payload.len(),
        );
        body.push(PROTOCOL_VERSION);
        body.push(KIND_REQUEST);
        body.push(self.operation.wire_code());
        body.extend_from_slice(self.token.as_bytes());
        put_length_u16(&mut body, scope.len(), "scope")?;
        body.extend_from_slice(scope.as_bytes());
        put_length_u16(&mut body, key.len(), "key")?;
        body.extend_from_slice(key.as_bytes());
        put_length_u32(&mut body, self.payload.len(), "payload")?;
        body.extend_from_slice(&self.payload);
        frame(body)
    }

    /// Decode one complete frame.
    pub fn decode(frame: &[u8]) -> Result<Self, ProtocolError> {
        let body = unframe(frame)?;
        Self::decode_body(body)
    }

    fn decode_body(body: &[u8]) -> Result<Self, ProtocolError> {
        let mut cursor = Cursor::new(body);
        expect_header(&mut cursor, KIND_REQUEST)?;
        let code = cursor.u8()?;
        let operation =
            Operation::from_wire(code).ok_or(ProtocolError::UnknownOperation { code })?;

        let token_bytes = cursor.take(TOKEN_BYTES)?;
        let token_array: [u8; TOKEN_BYTES] = token_bytes
            .try_into()
            .map_err(|_| ProtocolError::Truncated)?;
        let token = TokenId::from_bytes(token_array);

        let scope_len = cursor.u16()? as usize;
        if scope_len > MAX_SCOPE_BYTES {
            return Err(ProtocolError::FieldTooLong { field: "scope" });
        }
        let scope_bytes = cursor.take(scope_len)?;
        let scope = if scope_len == 0 {
            None
        } else {
            let scope = str::from_utf8(scope_bytes)
                .map_err(|_| ProtocolError::InvalidUtf8 { field: "scope" })?;
            check_scope(scope).map_err(|_| ProtocolError::InvalidField { field: "scope" })?;
            Some(scope.to_string())
        };

        let key_len = cursor.u16()? as usize;
        if key_len > MAX_KEY_ID_BYTES {
            return Err(ProtocolError::FieldTooLong { field: "key" });
        }
        let key_bytes = cursor.take(key_len)?;
        let key =
            str::from_utf8(key_bytes).map_err(|_| ProtocolError::InvalidUtf8 { field: "key" })?;
        let key = KeyId::new(key).map_err(|_| ProtocolError::InvalidField { field: "key" })?;

        let payload_len = cursor.u32()? as usize;
        let payload = cursor.take(payload_len)?.to_vec();
        cursor.finish()?;

        Ok(Request {
            operation,
            token,
            scope,
            key,
            payload,
        })
    }

    /// Read one request from `reader`.
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self, ProtocolError> {
        let body = read_frame(reader)?;
        Self::decode_body(&body)
    }

    /// Write one request to `writer`.
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<(), ProtocolError> {
        write_frame(writer, &self.encode()?)
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("operation", &self.operation)
            .field("token", &self.token)
            .field("scope", &self.scope)
            .field("key", &self.key)
            .field("payload_len", &self.payload.len())
            .finish()
    }
}

impl Response {
    /// Encode the response as one complete frame.
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        let mut body = Vec::new();
        body.push(PROTOCOL_VERSION);
        body.push(KIND_RESPONSE);
        match self {
            Response::Ok(result) => {
                body.push(STATUS_OK);
                put_length_u32(&mut body, result.len(), "result")?;
                body.extend_from_slice(result);
            }
            Response::Error(error) => {
                body.push(STATUS_ERROR);
                body.extend_from_slice(&error.code().to_be_bytes());
            }
        }
        frame(body)
    }

    /// Decode one complete frame.
    pub fn decode(frame: &[u8]) -> Result<Self, ProtocolError> {
        let body = unframe(frame)?;
        Self::decode_body(body)
    }

    fn decode_body(body: &[u8]) -> Result<Self, ProtocolError> {
        let mut cursor = Cursor::new(body);
        expect_header(&mut cursor, KIND_RESPONSE)?;
        let status = cursor.u8()?;
        match status {
            STATUS_OK => {
                let length = cursor.u32()? as usize;
                let result = cursor.take(length)?.to_vec();
                cursor.finish()?;
                Ok(Response::Ok(result))
            }
            STATUS_ERROR => {
                let code = cursor.u16()?;
                let error =
                    BrokerError::from_code(code).ok_or(ProtocolError::UnknownErrorCode { code })?;
                cursor.finish()?;
                Ok(Response::Error(error))
            }
            _ => Err(ProtocolError::InvalidField { field: "status" }),
        }
    }

    /// Read one response from `reader`.
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self, ProtocolError> {
        let body = read_frame(reader)?;
        Self::decode_body(&body)
    }

    /// Write one response to `writer`.
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<(), ProtocolError> {
        write_frame(writer, &self.encode()?)
    }
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Response::Ok(result) => write!(f, "Ok(<{} bytes>)", result.len()),
            Response::Error(error) => write!(f, "Error({error:?})"),
        }
    }
}

fn expect_header(cursor: &mut Cursor<'_>, expected_kind: u8) -> Result<(), ProtocolError> {
    let version = cursor.u8()?;
    if version != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion { version });
    }
    let kind = cursor.u8()?;
    if kind != expected_kind {
        return Err(ProtocolError::UnexpectedMessageKind { kind });
    }
    Ok(())
}

fn put_length_u16(
    buffer: &mut Vec<u8>,
    length: usize,
    field: &'static str,
) -> Result<(), ProtocolError> {
    let length = u16::try_from(length).map_err(|_| ProtocolError::FieldTooLong { field })?;
    buffer.extend_from_slice(&length.to_be_bytes());
    Ok(())
}

fn put_length_u32(
    buffer: &mut Vec<u8>,
    length: usize,
    field: &'static str,
) -> Result<(), ProtocolError> {
    let length = u32::try_from(length).map_err(|_| ProtocolError::FieldTooLong { field })?;
    buffer.extend_from_slice(&length.to_be_bytes());
    Ok(())
}

fn frame(body: Vec<u8>) -> Result<Vec<u8>, ProtocolError> {
    if body.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            length: u32::try_from(body.len()).unwrap_or(u32::MAX),
        });
    }
    let length =
        u32::try_from(body.len()).map_err(|_| ProtocolError::FrameTooLarge { length: u32::MAX })?;
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

fn unframe(frame: &[u8]) -> Result<&[u8], ProtocolError> {
    let mut cursor = Cursor::new(frame);
    let length = cursor.u32()?;
    if length as usize > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge { length });
    }
    let body = cursor.take(length as usize)?;
    cursor.finish()?;
    Ok(body)
}

fn read_frame<R: Read>(reader: &mut R) -> Result<Vec<u8>, ProtocolError> {
    let mut prefix = [0u8; 4];
    loop {
        match reader.read(&mut prefix[..1]) {
            Ok(0) => return Err(ProtocolError::Closed),
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(ProtocolError::Io(error)),
        }
    }
    reader.read_exact(&mut prefix[1..]).map_err(read_error)?;
    let length = u32::from_be_bytes(prefix);
    if length as usize > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge { length });
    }
    let mut body = vec![0u8; length as usize];
    reader.read_exact(&mut body).map_err(read_error)?;
    Ok(body)
}

fn write_frame<W: Write>(writer: &mut W, frame: &[u8]) -> Result<(), ProtocolError> {
    writer.write_all(frame).map_err(ProtocolError::Io)
}

fn read_error(error: std::io::Error) -> ProtocolError {
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        ProtocolError::Truncated
    } else {
        ProtocolError::Io(error)
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Cursor { bytes, position: 0 }
    }

    fn u8(&mut self) -> Result<u8, ProtocolError> {
        let byte = *self
            .bytes
            .get(self.position)
            .ok_or(ProtocolError::Truncated)?;
        self.position += 1;
        Ok(byte)
    }

    fn u16(&mut self) -> Result<u16, ProtocolError> {
        let bytes = self.take(2)?;
        let array: [u8; 2] = bytes.try_into().map_err(|_| ProtocolError::Truncated)?;
        Ok(u16::from_be_bytes(array))
    }

    fn u32(&mut self) -> Result<u32, ProtocolError> {
        let bytes = self.take(4)?;
        let array: [u8; 4] = bytes.try_into().map_err(|_| ProtocolError::Truncated)?;
        Ok(u32::from_be_bytes(array))
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], ProtocolError> {
        let end = self
            .position
            .checked_add(length)
            .ok_or(ProtocolError::Truncated)?;
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or(ProtocolError::Truncated)?;
        self.position = end;
        Ok(slice)
    }

    fn finish(self) -> Result<(), ProtocolError> {
        if self.position == self.bytes.len() {
            Ok(())
        } else {
            Err(ProtocolError::TrailingBytes)
        }
    }
}
