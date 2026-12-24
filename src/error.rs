use serde::Serialize;
use std::fmt;

#[derive(Debug, Clone, Serialize)]
pub struct ErrorPayload {
    pub error: ErrorBody,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrorBody {
    pub code: &'static str,
    pub message: String,
    #[serde(rename = "mysqlCode", skip_serializing_if = "Option::is_none")]
    pub mysql_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(rename = "filterIndex", skip_serializing_if = "Option::is_none")]
    pub filter_index: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct AppError {
    pub code: &'static str,
    pub message: String,
    pub mysql_code: Option<u16>,
    pub line: Option<u32>,
    pub filter_index: Option<usize>,
    pub status: u16,
}

impl AppError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            mysql_code: None,
            line: None,
            filter_index: None,
            status,
        }
    }

    pub fn with_filter_index(mut self, index: usize) -> Self {
        self.filter_index = Some(index);
        self
    }

    pub fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(400, code, message)
    }

    pub fn unauthorized(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(401, code, message)
    }

    pub fn forbidden(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(403, code, message)
    }

    pub fn not_found(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(404, code, message)
    }

    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(409, code, message)
    }

    pub fn internal(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(500, code, message)
    }

    pub fn sql(message: impl Into<String>, mysql_code: Option<u16>, line: Option<u32>) -> Self {
        Self {
            code: "sql",
            message: message.into(),
            mysql_code,
            line,
            filter_index: None,
            status: 400,
        }
    }

    pub fn from_mysql(err: mysql_async::Error) -> Self {
        match err {
            mysql_async::Error::Server(srv) => {
                if srv.code == 1317 {
                    return Self {
                        code: "cancelled",
                        message: srv.message,
                        mysql_code: Some(srv.code),
                        line: None,
                        filter_index: None,
                        status: 400,
                    };
                }
                let line = extract_sql_line(&srv.message);
                Self::sql(srv.message, Some(srv.code), line)
            }
            other => {
                // Avoid leaking connection parameters or credentials in driver errors
                Self::internal("db_error", sanitize_driver_error(&other.to_string()))
            }
        }
    }

    pub fn to_payload(&self) -> ErrorPayload {
        ErrorPayload {
            error: ErrorBody {
                code: self.code,
                message: self.message.clone(),
                mysql_code: self.mysql_code,
                line: self.line,
                filter_index: self.filter_index,
            },
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AppError {}

impl From<mysql_async::Error> for AppError {
    fn from(err: mysql_async::Error) -> Self {
        Self::from_mysql(err)
    }
}

pub type Result<T> = std::result::Result<T, AppError>;

fn extract_sql_line(msg: &str) -> Option<u32> {
    let marker = "at line ";
    let idx = msg.rfind(marker)?;
    let rest = &msg[idx + marker.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn sanitize_driver_error(raw: &str) -> String {
    if raw.to_ascii_lowercase().contains("password") {
        return "Database connection or authentication failed".to_string();
    }
    raw.to_string()
}

/// Password wrapper that redacts debug output and clears memory on drop.
#[derive(Clone)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // Clear bytes in place so credentials do not linger in freed heap memory
        unsafe {
            let bytes = self.0.as_bytes_mut();
            for b in bytes.iter_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        self.0.clear();
    }
}
