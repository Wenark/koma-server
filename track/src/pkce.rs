use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::{TrackError, TrackResult};

const MAX_ATTEMPTS: usize = 64;
const ATTEMPT_TTL: Duration = Duration::from_mins(15);

struct PkceAttempt {
    state: String,
    verifier: String,
    created_at: Instant,
}

#[derive(Default)]
pub struct PkceStore {
    attempts: Mutex<VecDeque<PkceAttempt>>,
}

impl PkceStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(
        &self,
        generate_verifier: impl FnOnce() -> Option<String>,
    ) -> TrackResult<(String, String)> {
        let verifier = generate_verifier()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| TrackError::io("Failed to generate PKCE code verifier"))?;
        let state = generate_state()?;
        let now = Instant::now();
        let mut guard = self.attempts.lock().unwrap_or_else(PoisonError::into_inner);
        prune_expired(&mut guard, now);
        while guard.len() >= MAX_ATTEMPTS {
            guard.pop_front();
        }
        guard.push_back(PkceAttempt {
            state: state.clone(),
            verifier: verifier.clone(),
            created_at: now,
        });
        Ok((state, verifier))
    }

    pub fn take(&self, state: Option<&str>) -> TrackResult<String> {
        let now = Instant::now();
        let mut guard = self.attempts.lock().unwrap_or_else(PoisonError::into_inner);
        prune_expired(&mut guard, now);
        match state {
            Some(expected) => {
                let expected = expected.split('#').next().unwrap_or(expected);
                let position = guard
                    .iter()
                    .position(|attempt| attempt.state == expected)
                    .ok_or_else(|| {
                        TrackError::message("OAuth authorization session expired or invalid")
                    })?;
                let attempt = guard
                    .remove(position)
                    .ok_or_else(|| TrackError::message("OAuth authorization session invalid"))?;
                Ok(attempt.verifier)
            }
            None => guard
                .pop_back()
                .map(|attempt| attempt.verifier)
                .ok_or_else(|| TrackError::message("No active OAuth authorization session")),
        }
    }
}

fn prune_expired(attempts: &mut VecDeque<PkceAttempt>, now: Instant) {
    while let Some(front) = attempts.front() {
        if now.saturating_duration_since(front.created_at) > ATTEMPT_TTL {
            attempts.pop_front();
        } else {
            break;
        }
    }
}

fn generate_state() -> TrackResult<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| TrackError::io(format!("Failed to generate OAuth state: {error}")))?;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_auth_urls_preserve_earlier_attempts_and_consume_once() {
        let store = PkceStore::new();
        let (state_a, verifier_a) = store.issue(|| Some("verifier-a".to_owned())).unwrap();
        let (state_b, verifier_b) = store.issue(|| Some("verifier-b".to_owned())).unwrap();
        assert_ne!(state_a, state_b);

        assert_eq!(store.take(Some(&state_a)).unwrap(), verifier_a);
        assert!(store.take(Some(&state_a)).is_err());
        assert_eq!(store.take(Some(&state_b)).unwrap(), verifier_b);
        assert!(store.take(None).is_err());
    }

    #[test]
    fn rng_failure_returns_error() {
        let store = PkceStore::new();
        assert!(store.issue(|| None).is_err());
    }
}
