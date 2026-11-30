//! Diagnostic projection of the errors of this crate (ADR 0090 §6, ADR 0091 phase 2).

use crate::NetError;
use crate::ldap::AuthError;
use flown6_log::{Diagnostic, EventCode};

pub mod codes {
    flown6_log::codes! {
        IO = "net.io", "network I/O error";
        TLS = "net.tls", "TLS error";
        HTTP = "net.http", "HTTP error";
        TIMEOUT = "net.timeout", "network timeout";
        OTHER = "net.other", "network error";
        AUTH_REJECTED = "net.auth_rejected", "sign-in rejected";
        AUTH_UNAVAILABLE = "net.auth_unavailable", "directory server unavailable";
    }
}

impl Diagnostic for NetError {
    fn code(&self) -> EventCode {
        match self {
            NetError::Io(_) => codes::IO,
            NetError::Tls(_) => codes::TLS,
            NetError::Http(_) => codes::HTTP,
            NetError::Timeout(_) => codes::TIMEOUT,
            NetError::Other(_) => codes::OTHER,
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            NetError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl Diagnostic for AuthError {
    fn code(&self) -> EventCode {
        match self {
            AuthError::Rejected => codes::AUTH_REJECTED,
            AuthError::Unavailable(_) => codes::AUTH_UNAVAILABLE,
        }
    }
}
