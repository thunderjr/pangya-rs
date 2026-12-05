//! The locker (issue #6, the Dolfini storage): status, password lifecycle, stored Pang and
//! stored items.
//!
//! Behaviour is SuperSS-Dev's (`Server Lib/Game Server/GAME/channel.cpp:14227-14897`), the only
//! reference with the whole locker, with these deliberate differences:
//!
//! - SuperSS never checks the unlock before a move (its `pass_check` flag is only read by the
//!   status reply, `TYPE/pangya_game_st.h:1794-1802`); here moves, balances and pages need the
//!   locker unlocked on this connection, by creating the password or entering it.
//! - SuperSS stores a batch of items one at a time and keeps those stored before a failure
//!   (`GAME/channel.cpp:14612-14717`); here a batch moves all or none.
//! - SuperSS lets `0x00D0` overwrite an existing password (`channel.cpp:14227-14275`); here it
//!   is refused once one is set, so changing it needs the old one (`0x00D1`).
//! - No reference limits wrong guesses; a four-character password is cheap to guess, so after
//!   [`MAX_WRONG_PASSWORDS`] wrong answers a connection gets "wrong" without a comparison.

use pangya_domain::{LockerPassword, LockerState};
use pangya_protocol::LOCKER_PASSWORD_MAX;
use rand::{RngCore as _, rngs::OsRng};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

/// Wrong password answers allowed per connection.
pub(crate) const MAX_WRONG_PASSWORDS: u8 = 5;

/// Connection-local locker state.
#[derive(Debug, Default)]
pub(crate) struct LockerSession {
    /// Whether this connection created or entered the password.
    pub unlocked: bool,
    /// Wrong password answers so far.
    pub wrong: u8,
}

/// SuperSS's two length refusals, in its order: empty, then too long.
pub(crate) enum PasswordShape {
    Empty,
    TooLong,
    Valid,
}

pub(crate) fn shape(password: &[u8]) -> PasswordShape {
    if password.is_empty() {
        PasswordShape::Empty
    } else if password.len() > LOCKER_PASSWORD_MAX {
        PasswordShape::TooLong
    } else {
        PasswordShape::Valid
    }
}

/// Salts and hashes a new password.
pub(crate) fn seal(password: &[u8]) -> LockerPassword {
    let mut salt = [0_u8; 16];
    OsRng.fill_bytes(&mut salt);
    LockerPassword {
        salt,
        hash: digest(&salt, password),
    }
}

fn digest(salt: &[u8; 16], password: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"pangya-locker");
    hasher.update(salt);
    hasher.update(password);
    hasher.finalize().into()
}

impl LockerSession {
    /// Checks a password against the stored one, counting a wrong answer. Past the limit every
    /// answer is wrong.
    pub(crate) fn verify(&mut self, state: &LockerState, password: &[u8]) -> bool {
        if self.wrong >= MAX_WRONG_PASSWORDS {
            return false;
        }
        let matches = state
            .password
            .is_some_and(|stored| bool::from(digest(&stored.salt, password).ct_eq(&stored.hash)));
        if !matches {
            self.wrong += 1;
        }
        matches
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_password_verifies_and_wrong_answers_run_out() {
        let state = LockerState {
            password: Some(seal(b"1234")),
            ..LockerState::default()
        };
        let mut session = LockerSession::default();
        assert!(session.verify(&state, b"1234"));
        for _ in 0..MAX_WRONG_PASSWORDS {
            assert!(!session.verify(&state, b"0000"));
        }
        assert!(!session.verify(&state, b"1234"), "locked out");
        assert!(!LockerSession::default().verify(&LockerState::default(), b"1234"));
    }
}
