//! The runtime error kinds and the HTTP status and envelope `server.py` gives each.

use serde_json::{Map, Value, json};

use crate::{ProviderError, ToolError, questions::QuestionError};

#[derive(Clone, Debug)]
pub enum CoreError {
    /// 404: `NotFound`.
    NotFound(String),
    /// 404: `InputNotFound`.
    InputNotFound(String),
    /// 409: `Busy`.
    Busy(String),
    /// 409: `InputBusy`.
    InputBusy(String),
    /// 409: `Conflict`; `payload` keys are merged into the envelope.
    Conflict { message: String, code: Option<String>, payload: Option<Map<String, Value>> },
    /// 403 `not_holder`: the Manager's `Forbidden`.
    Forbidden(String),
    /// Any status with an optional `code`: `GitError`, `VoiceError` and the like.
    Status { status: u16, message: String, code: Option<String> },
    /// A ready envelope: `CursorError`, which also sets the `x-nexus-log-generation` header from
    /// `payload["generation"]`.
    Cursor { status: u16, message: String, payload: Value },
    /// 400: `ToolError`.
    Tool(String),
    /// 502: `ProviderError`, `AuthError`, `CredentialError`, `OneshotError`.
    Upstream(String),
    /// 400: `ValueError`, `KeyError`, `TypeError`.
    Invalid(String),
    /// 500: anything else.
    Internal(String),
}

impl CoreError {
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict { message: message.into(), code: None, payload: None }
    }

    /// `RevisionConflict`: a mutation expected an older revision and changed nothing.
    pub fn revision_conflict(message: impl Into<String>, current: i64, resource: &str) -> Self {
        let payload = json!({"revision": current, "current_revision": current, "resource": resource});
        Self::Conflict {
            message: message.into(),
            code: Some("revision_conflict".into()),
            payload: payload.as_object().cloned(),
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::NotFound(m) | Self::InputNotFound(m) | Self::Busy(m) | Self::InputBusy(m) => m,
            Self::Forbidden(m) | Self::Tool(m) | Self::Upstream(m) | Self::Invalid(m) | Self::Internal(m) => m,
            Self::Conflict { message, .. } | Self::Status { message, .. } | Self::Cursor { message, .. } => message,
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::NotFound(_) | Self::InputNotFound(_) => 404,
            Self::Busy(_) | Self::InputBusy(_) | Self::Conflict { .. } => 409,
            Self::Forbidden(_) => 403,
            Self::Status { status, .. } | Self::Cursor { status, .. } => *status,
            Self::Tool(_) | Self::Invalid(_) => 400,
            Self::Upstream(_) => 502,
            Self::Internal(_) => 500,
        }
    }

    /// The response body: `{"error": message, "code"?, ...payload}`.
    pub fn envelope(&self) -> Value {
        if let Self::Cursor { payload, .. } = self {
            return payload.clone();
        }
        let mut body = json!({"error": self.message()});
        match self {
            Self::Forbidden(_) => body["code"] = "not_holder".into(),
            Self::Conflict { code, payload, .. } => {
                if let Some(code) = code {
                    body["code"] = code.as_str().into();
                }
                for (k, v) in payload.iter().flatten() {
                    body[k.as_str()] = v.clone();
                }
            }
            Self::Status { code: Some(code), .. } => body["code"] = code.as_str().into(),
            _ => {}
        }
        body
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CoreError {}

impl From<ToolError> for CoreError {
    fn from(e: ToolError) -> Self {
        Self::Tool(e.0)
    }
}

impl From<ProviderError> for CoreError {
    fn from(e: ProviderError) -> Self {
        Self::Upstream(e.message)
    }
}

impl From<QuestionError> for CoreError {
    fn from(e: QuestionError) -> Self {
        Self::Invalid(e.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelopes() {
        let error = CoreError::revision_conflict("old", 3, "p");
        assert_eq!(error.status(), 409);
        assert_eq!(
            error.envelope().to_string(),
            r#"{"error":"old","code":"revision_conflict","revision":3,"current_revision":3,"resource":"p"}"#
        );
        assert_eq!(CoreError::Forbidden("no".into()).envelope()["code"], "not_holder");
    }
}
