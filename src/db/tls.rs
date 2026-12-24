use crate::error::AppError;
use mysql_async::{DriverError, Error, IoError, SslOpts};
use serde::{Deserialize, Serialize};

/// Ordered from loosest to strictest, so a server-wide minimum can be compared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    Off,
    #[default]
    Preferred,
    Required,
    Verify,
}

impl TlsMode {
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "off" => Self::Off,
            "preferred" => Self::Preferred,
            "required" => Self::Required,
            "verify" => Self::Verify,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct TlsConfig {
    pub mode: TlsMode,
    /// PEM certificates. When set, only these are trusted, not the public ones.
    pub ca: Option<Vec<u8>>,
}

impl TlsConfig {
    pub(super) fn ssl_opts(&self) -> Option<SslOpts> {
        let opts = match self.mode {
            TlsMode::Off => return None,
            TlsMode::Preferred | TlsMode::Required => {
                SslOpts::default().with_danger_accept_invalid_certs(true)
            }
            TlsMode::Verify => SslOpts::default(),
        };
        Some(match &self.ca {
            Some(pem) if self.mode == TlsMode::Verify => opts
                .with_root_certs(vec![pem.clone().into()])
                .with_disable_built_in_roots(true),
            _ => opts,
        })
    }
}

pub(super) fn server_has_no_tls(err: &Error) -> bool {
    matches!(err, Error::Driver(DriverError::NoClientSslFlagFromServer))
}

/// Names what went wrong with encryption, so nobody mistakes it for a wrong address.
pub(super) fn connect_error(err: Error, mode: TlsMode) -> AppError {
    if server_has_no_tls(&err) {
        return AppError::bad_request(
            "tls_unavailable",
            "The database server does not offer encrypted connections",
        );
    }
    let detail = match &err {
        Error::Io(IoError::Tls(e)) => e.to_string(),
        // rustls reports a failed handshake as invalid data, a closed one as an early end
        Error::Io(IoError::Io(e))
            if e.kind() == std::io::ErrorKind::InvalidData
                || e.to_string().contains("tls handshake") =>
        {
            e.to_string()
        }
        _ => return AppError::from_mysql(err),
    };
    // Other modes never ask for trust, there it is a certificate rustls cannot read, such as version 1
    let code = if mode == TlsMode::Verify && detail.contains("invalid peer certificate") {
        "tls_untrusted"
    } else {
        "tls_failed"
    };
    AppError::bad_request(code, format!("Encrypted connection failed: {detail}"))
}
