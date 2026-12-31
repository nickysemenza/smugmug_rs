/*
 * Copyright (c) 2025 Craig Hamilton and Contributors.
 * Licensed under either of
 *  - Apache License, Version 2.0 <http://www.apache.org/licenses/LICENSE-2.0> OR
 *  - MIT license <http://opensource.org/licenses/MIT>
 *  at your option.
 */

use crate::v2::ApiErrorCodes;
use num_enum::TryFromPrimitiveError;
use std::io;
use thiserror::Error;

/// Whether a failed request may have taken effect on SmugMug.
///
/// Callers performing non-idempotent operations such as image uploads should inspect
/// [`SmugMugError::outcome`] before retrying: retrying after [`RequestOutcome::Uncertain`]
/// can publish a duplicate image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestOutcome {
    /// The request never took effect on SmugMug (e.g. connect failure, 429, 503).
    NeverSent,
    /// SmugMug answered and declined the request (e.g. 4xx or upload `stat: "fail"`).
    Declined,
    /// The request was sent (or may have been) and no usable confirmation came back.
    Uncertain,
}

/// Error conditions that can be returned
#[derive(Error, Debug)]
pub enum SmugMugError {
    #[error("I/O error")]
    Io(#[from] io::Error),

    #[error("Request network error")]
    Request(#[from] reqwest::Error),

    #[error("Authorization error. {0}")]
    Auth(String),

    #[error("Deserialization error")]
    Deserialization(#[from] serde_json::Error),

    #[error("URL Parse error")]
    UrlParsing(#[from] url::ParseError),

    #[error("This is not an album")]
    NotAnAlbum(),

    #[error("This is not a folder")]
    NotAFolder(),

    #[error("Client not found")]
    ClientNotFound(),

    #[error("Image archive not found for: {0} image key:{1}")]
    ImageArchiveNotFound(String, String),

    #[error("Expected response missing")]
    ResponseMissing(),

    #[error("API Response was error: {0}, msg: {1}")]
    ApiResponse(u32, String),

    #[error("API Response error code is invalid")]
    ApiResponseCode(#[from] TryFromPrimitiveError<ApiErrorCodes>),

    #[error("API Response is a too many requests error. Retry after {0} seconds")]
    ApiResponseTooManyRequests(u64),

    #[error("API Response is a service unavailable error")]
    ServiceUnavailable { retry_after: Option<u64> },

    #[error("API Response is malformed: {0:?}")]
    ApiResponseMalformed(serde_json::Error),

    #[error("Failed serializing to JSON: {0}")]
    JsonSerialization(String),

    #[error("Upload declined ({code:?}): {message}")]
    UploadDeclined { code: Option<u32>, message: String },

    #[error("Request was sent but SmugMug did not confirm the result: {0}")]
    Uncertain(String),

    #[error("Archive checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },

    #[error("Archive size mismatch: expected {expected} bytes, got {actual} bytes")]
    SizeMismatch { expected: u64, actual: u64 },

    #[error("Invalid input: {0}")]
    InvalidInput(String),
}

impl SmugMugError {
    /// Classifies whether this failure happened before the request took effect, was declined by
    /// SmugMug, or left the server-side outcome unknown.
    pub fn outcome(&self) -> RequestOutcome {
        match self {
            Self::ApiResponseTooManyRequests(_)
            | Self::ServiceUnavailable { .. }
            | Self::UrlParsing(_)
            | Self::ClientNotFound()
            | Self::JsonSerialization(_)
            | Self::Io(_) => RequestOutcome::NeverSent,
            Self::Auth(_)
            | Self::NotAnAlbum()
            | Self::NotAFolder()
            | Self::ImageArchiveNotFound(_, _)
            | Self::UploadDeclined { .. }
            | Self::InvalidInput(_) => RequestOutcome::Declined,
            Self::ApiResponse(code, _) => match *code {
                429 | 503 => RequestOutcome::NeverSent,
                400..=499 => RequestOutcome::Declined,
                _ => RequestOutcome::Uncertain,
            },
            Self::Request(err) => {
                if let Some(status) = err.status() {
                    match status.as_u16() {
                        429 | 503 => RequestOutcome::NeverSent,
                        400..=499 => RequestOutcome::Declined,
                        _ => RequestOutcome::Uncertain,
                    }
                } else if err.is_builder() || is_connect_error(err) {
                    RequestOutcome::NeverSent
                } else {
                    RequestOutcome::Uncertain
                }
            }
            Self::Uncertain(_)
            | Self::ApiResponseMalformed(_)
            | Self::ResponseMissing()
            | Self::Deserialization(_)
            | Self::ApiResponseCode(_)
            | Self::ChecksumMismatch { .. }
            | Self::SizeMismatch { .. } => RequestOutcome::Uncertain,
        }
    }

    /// Returns the `Retry-After` delay in seconds if SmugMug provided one.
    pub fn retry_after_seconds(&self) -> Option<u64> {
        match self {
            Self::ApiResponseTooManyRequests(secs) => Some(*secs),
            Self::ServiceUnavailable { retry_after } => *retry_after,
            _ => None,
        }
    }
}

pub(crate) fn is_connect_error(err: &reqwest::Error) -> bool {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        err.is_connect()
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = err;
        false
    }
}

pub(crate) const MAX_ERROR_MESSAGE_CHARS: usize = 200;

/// Collapses a server-supplied message onto a single line bounded to [`MAX_ERROR_MESSAGE_CHARS`].
pub(crate) fn sanitize_error_message(msg: &str) -> String {
    let mut out = String::new();
    for word in msg
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|s| !s.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() >= MAX_ERROR_MESSAGE_CHARS {
            return out
                .chars()
                .take(MAX_ERROR_MESSAGE_CHARS)
                .collect::<String>()
                .trim_end()
                .to_string();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_multiline_and_long_error_messages() {
        let raw = format!("  first line\nsecond\tline\r\n{}", "x".repeat(300));
        let clean = sanitize_error_message(&raw);
        assert!(!clean.contains('\n') && !clean.contains('\r'));
        assert_eq!(clean.chars().count(), MAX_ERROR_MESSAGE_CHARS);
        assert!(clean.starts_with("first line second line "));
    }

    #[test]
    fn classifies_outcomes_and_retry_after() {
        let busy = SmugMugError::ServiceUnavailable {
            retry_after: Some(7),
        };
        assert_eq!(busy.outcome(), RequestOutcome::NeverSent);
        assert_eq!(busy.retry_after_seconds(), Some(7));

        let declined = SmugMugError::UploadDeclined {
            code: Some(64),
            message: "bad".into(),
        };
        assert_eq!(declined.outcome(), RequestOutcome::Declined);
        assert_eq!(declined.retry_after_seconds(), None);

        assert_eq!(
            SmugMugError::Uncertain("dropped".into()).outcome(),
            RequestOutcome::Uncertain
        );
    }
}
