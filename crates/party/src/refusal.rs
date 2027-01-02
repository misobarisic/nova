//! Why a room or an invite turns someone away.
//!
//! The wording crosses the network from hosts running other versions and is
//! shown or used as a translation key, so it must not change.
use std::fmt;

const INVITE_EXPIRED: &str = "invite expired";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Something is wrong with the invite; the text says what.
    Invite(&'static str),
    Full,
    OwnParty,
    Revoked,
    Ended,
}

impl Refusal {
    pub(crate) const INVITE_EXPIRED: Self = Self::Invite(INVITE_EXPIRED);

    /// The refusal behind a failed party request, whether this device raised it
    /// or the host sent it. `None` for connection and protocol failures.
    pub fn of(error: &anyhow::Error) -> Option<Self> {
        error
            .downcast_ref()
            .copied()
            .or_else(|| Self::from_host(crate::service::host_message(error)?))
    }

    /// Hosts send their reason as text.
    fn from_host(message: &str) -> Option<Self> {
        [
            Self::INVITE_EXPIRED,
            Self::Full,
            Self::OwnParty,
            Self::Revoked,
            Self::Ended,
        ]
        .into_iter()
        .find(|refusal| refusal.text() == message)
    }

    fn text(self) -> &'static str {
        match self {
            Self::Invite(reason) => reason,
            Self::Full => "party is full",
            Self::OwnParty => "host cannot join itself",
            Self::Revoked => "party membership revoked",
            Self::Ended => "party has ended",
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text())
    }
}

impl std::error::Error for Refusal {}
