use moota_engine::adb;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    Busy,
    Stopped,
    Unplugged,
    BadInput,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppError {
    pub code: ErrorCode,
    pub message: String,
}

impl AppError {
    pub fn busy() -> Self {
        Self {
            code: ErrorCode::Busy,
            message: "Another job is already running. Wait for it to finish or stop it first."
                .to_string(),
        }
    }

    pub fn closing() -> Self {
        Self {
            code: ErrorCode::Busy,
            message: "Moota is closing.".to_string(),
        }
    }

    pub fn stopped() -> Self {
        Self {
            code: ErrorCode::Stopped,
            message: "Stopped. Run it again whenever you are ready.".to_string(),
        }
    }

    pub fn unplugged() -> Self {
        Self {
            code: ErrorCode::Unplugged,
            message: "Lost the connection to the phone. Plug it back in and try again.".to_string(),
        }
    }

    pub fn bad_input(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::BadInput,
            message: message.into(),
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Failed,
            message: message.into(),
        }
    }

    /// Maps an `adb::Error` directly by variant, never by searching text.
    pub fn from_adb(err: adb::Error) -> Self {
        match err {
            adb::Error::Stopped => Self::stopped(),
            adb::Error::Lost(_) => Self::unplugged(),
            other => Self::failed(other.to_string()),
        }
    }

    /// Walks an error chain to classify `Stopped` and `Lost` by type, never by searching text.
    pub fn from_chain<'a>(
        chain: impl IntoIterator<Item = &'a (dyn std::error::Error + 'static)>,
        message: String,
    ) -> Self {
        let mut unplugged = false;
        for cause in chain {
            match cause.downcast_ref::<adb::Error>() {
                Some(adb::Error::Stopped) => return Self::stopped(),
                Some(adb::Error::Lost(_)) => unplugged = true,
                _ => {}
            }
        }
        if unplugged {
            Self::unplugged()
        } else {
            Self::failed(message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn from_chain_classifies_by_type_not_text() {
        let text_only = io::Error::other("stopped because lost the connection to the phone");
        let err = AppError::from_chain(
            [&text_only as &(dyn std::error::Error + 'static)],
            text_only.to_string(),
        );
        assert_eq!(err.code, ErrorCode::Failed);

        let stopped = adb::Error::Stopped;
        let err = AppError::from_chain(
            [&stopped as &(dyn std::error::Error + 'static)],
            "ignored".to_string(),
        );
        assert_eq!(err.code, ErrorCode::Stopped);

        let lost = adb::Error::Lost(io::Error::other("gone"));
        let err = AppError::from_chain(
            [&lost as &(dyn std::error::Error + 'static)],
            "ignored".to_string(),
        );
        assert_eq!(err.code, ErrorCode::Unplugged);
    }

    #[test]
    fn error_codes_serialize_as_camel_case() {
        let cases = [
            (AppError::busy(), "busy"),
            (AppError::closing(), "busy"),
            (AppError::stopped(), "stopped"),
            (AppError::unplugged(), "unplugged"),
            (AppError::bad_input("bad"), "badInput"),
            (AppError::failed("fail"), "failed"),
        ];
        for (err, expected_code) in cases {
            let val = serde_json::to_value(&err).unwrap();
            assert_eq!(val["code"], expected_code);
            assert_eq!(val["message"], err.message);
        }
    }
}
