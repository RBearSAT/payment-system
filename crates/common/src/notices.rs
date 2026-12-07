//! Customer notices: what the Bank tells a person about their own accounts and payments
//! (the Broker writes and keeps them: `services/broker/src/notices.rs`; Account
//! Management's Notices page shows them, and the header counts the unread ones).
//!
//! Notices are personal: everyone, admins too, sees only their own.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The most notices one page lists.
pub const MAX_NOTICES: i64 = 100;
/// How long a notice is kept: removed as the Broker closes the days.
pub const KEEP_MONTHS: i32 = 12;

/// What a notice is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// A deposit unused for a year was made dormant.
    Dormant,
    /// A dormant deposit is active again.
    Reactivated,
    /// An admin froze, unfroze or closed an account.
    Status,
    /// An account was given to someone else (its old and new owner are told).
    Owner,
    /// A payment couldn't be sent, or the bank reported that it failed.
    PaymentFailed,
    /// A month closed: its statement is ready.
    Statement,
    /// A certificate of deposit matures in 30 days.
    Maturing,
    /// A certificate of deposit matured (renewed or paid out), or was closed early.
    Matured,
}

impl NoticeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dormant => "dormant",
            Self::Reactivated => "reactivated",
            Self::Status => "status",
            Self::Owner => "owner",
            Self::PaymentFailed => "payment_failed",
            Self::Statement => "statement",
            Self::Maturing => "maturing",
            Self::Matured => "matured",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Dormant,
            Self::Reactivated,
            Self::Status,
            Self::Owner,
            Self::PaymentFailed,
            Self::Statement,
            Self::Maturing,
            Self::Matured,
        ]
        .into_iter()
        .find(|k| k.as_str() == s)
    }

    /// A short heading for the page: "Account dormant".
    pub fn title(self) -> &'static str {
        match self {
            Self::Dormant => "Account dormant",
            Self::Reactivated => "Account active again",
            Self::Status => "Account status changed",
            Self::Owner => "Account owner changed",
            Self::PaymentFailed => "Payment failed",
            Self::Statement => "Statement ready",
            Self::Maturing => "Certificate maturing soon",
            Self::Matured => "Certificate matured",
        }
    }
}

/// One notice (`GET /v1/notices`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub id: i64,
    pub kind: NoticeKind,
    /// The account it's about, when there is one ("ACC-00001001").
    pub account_ref: Option<String>,
    /// The payment it's about, when there is one.
    pub instruction_id: Option<i64>,
    pub message: String,
    pub created_at: DateTime<Utc>,
    pub read: bool,
}

/// `GET /v1/notices[?limit=]`: the signed-in person's notices, newest first, and how
/// many are unread in all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notices {
    pub notices: Vec<Notice>,
    pub unread: i64,
}

/// `GET /v1/notices/unread`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadCount {
    pub unread: i64,
}

/// `POST /v1/notices/read`: mark the person's notices up to and including `up_to` as read
/// (the newest one the page showed, so a notice that arrives meanwhile stays unread).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkRead {
    pub up_to: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip() {
        for k in [
            NoticeKind::Dormant,
            NoticeKind::Reactivated,
            NoticeKind::Status,
            NoticeKind::Owner,
            NoticeKind::PaymentFailed,
            NoticeKind::Statement,
        ] {
            assert_eq!(NoticeKind::parse(k.as_str()), Some(k));
            let json = serde_json::to_string(&k).unwrap();
            assert_eq!(json, format!("\"{}\"", k.as_str()));
        }
        assert_eq!(NoticeKind::parse("other"), None);
    }
}
