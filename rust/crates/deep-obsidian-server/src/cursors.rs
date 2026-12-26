//! Stateless, authenticated continuation and bounded scan admission.
//! The service owns a random key. Neither queries nor note histories are stored.
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chacha20poly1305::{
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
    XChaCha20Poly1305, XNonce,
};
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};

use crate::mcp::AppState;

const INVALID: &str = "invalid_cursor: expired service key, altered token or different search/access scope. Start again without cursor.";
const BUSY: &str = "scan_busy: retry this page later";
const TTL: Duration = Duration::from_secs(600);
const MAX_TOKEN: usize = 32768;

type Digest32 = [u8; 32];

pub(crate) struct Binding {
    identity: Digest32,
    scope: Digest32,
}

impl Binding {
    pub fn new(state: &AppState, tool: &str, filters: &serde_json::Value) -> Result<Self, String> {
        let principal = state.access.as_ref().map(|a| &a.principal);
        let grants = if let Some(p) = principal {
            let store = state.control.as_ref().ok_or("access denied")?;
            if !store.principal_valid(p).map_err(|_| "access denied")? {
                return Err("access denied".into());
            }
            Some(store.grants(&p.user_id).map_err(|_| "access denied")?)
        } else {
            None
        };
        if let Some(auth) = &state.upload_authorization {
            let valid = match principal {
                Some(p) => auth.principal(state).as_ref() == Some(p),
                None => auth.valid_for_classic(state),
            };
            if !valid {
                return Err("access denied".into());
            }
        }
        let mounts: Vec<_> = state
            .router
            .mounts()
            .iter()
            .map(|m| (&m.id, &m.mount_at, m.backend.storage_id()))
            .collect();
        use crate::auth::UploadAuthorization;
        let authorization = match &state.upload_authorization {
            Some(UploadAuthorization::Control(id)) => digest(&("control", id)),
            Some(UploadAuthorization::Legacy(id)) => digest(&("legacy", id)),
            Some(UploadAuthorization::OAuth(id)) => digest(&("oauth", id)),
            Some(UploadAuthorization::Local) | None => digest(&"local"),
        };
        let identity = digest(&(principal, authorization));
        let scope = digest(&("live-v1", identity, grants, mounts, tool, filters));
        Ok(Self { identity, scope })
    }

    pub fn revalidate(
        &self,
        state: &AppState,
        tool: &str,
        filters: &serde_json::Value,
    ) -> Result<(), String> {
        if Self::new(state, tool, filters)?.scope != self.scope {
            return Err("access scope changed during scan".into());
        }
        Ok(())
    }
}

fn digest(value: &impl Serialize) -> Digest32 {
    Sha256::digest(serde_json::to_vec(value).expect("serializable cursor scope")).into()
}

pub(crate) struct Cursors {
    cipher: XChaCha20Poly1305,
    started: Instant,
    admission: Mutex<Admission>,
}

impl Default for Cursors {
    fn default() -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(&XChaCha20Poly1305::generate_key(&mut OsRng)),
            started: Instant::now(),
            admission: Mutex::default(),
        }
    }
}

impl Cursors {
    pub fn seal(&self, binding: &Binding, value: &impl Serialize) -> Result<String, String> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let expires = (self.started.elapsed() + TTL).as_secs();
        let bytes = serde_json::to_vec(&(expires, value)).map_err(|e| e.to_string())?;
        let encrypted = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: &bytes,
                    aad: &binding.scope,
                },
            )
            .map_err(|_| INVALID)?;
        let token = URL_SAFE_NO_PAD.encode([nonce.as_slice(), &encrypted].concat());
        if token.len() > MAX_TOKEN {
            return Err("scan_capacity: continuation too large".into());
        }
        Ok(token)
    }

    pub fn open<T: DeserializeOwned>(&self, binding: &Binding, token: &str) -> Result<T, String> {
        self.open_at(binding, token, self.started.elapsed())
    }

    fn open_at<T: DeserializeOwned>(
        &self,
        binding: &Binding,
        token: &str,
        now: Duration,
    ) -> Result<T, String> {
        if token.len() > MAX_TOKEN {
            return Err(INVALID.into());
        }
        let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| INVALID)?;
        let (nonce, msg) = bytes.split_at_checked(24).ok_or(INVALID)?;
        let bytes = self
            .cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg,
                    aad: &binding.scope,
                },
            )
            .map_err(|_| INVALID)?;
        let (expires, value): (u64, T) = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
        if now.as_secs() >= expires {
            return Err("expired_cursor: start again without cursor".into());
        }
        Ok(value)
    }

    pub fn admit(&self, binding: &Binding) -> Result<Permit<'_>, String> {
        self.admit_at(binding, self.started.elapsed().as_secs())
    }

    fn admit_at(&self, binding: &Binding, now: u64) -> Result<Permit<'_>, String> {
        let mut guard = self.admission.lock().map_err(|_| BUSY)?;
        let Admission {
            active,
            window,
            requests,
            users,
        } = &mut *guard;
        if *window != now {
            *window = now;
            *requests = 0;
            users.retain(|_, (live, rate)| {
                *rate = 0;
                *live != 0
            });
        }
        if *active >= 4 || *requests >= 480 {
            return Err(BUSY.into());
        }
        let (live, rate) = users.entry(binding.identity).or_default();
        if *live >= 2 || *rate >= 120 {
            return Err(BUSY.into());
        }
        *live += 1;
        *rate += 1;
        *active += 1;
        *requests += 1;
        Ok(Permit {
            cursors: self,
            identity: binding.identity,
        })
    }
}

#[derive(Default)]
struct Admission {
    active: usize,
    window: u64,
    requests: usize,
    users: HashMap<Digest32, (usize, usize)>,
}

pub(crate) struct Permit<'a> {
    cursors: &'a Cursors,
    identity: Digest32,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut guard = self.cursors.admission.lock().expect("scan admission");
        guard.active -= 1;
        guard.users.get_mut(&self.identity).expect("active scan").0 -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuation_expires_and_cannot_cross_restart_or_scope() {
        let service = Cursors::default();
        let scope = Binding {
            identity: [1; 32],
            scope: [2; 32],
        };
        let other = Binding {
            identity: [1; 32],
            scope: [3; 32],
        };
        let token = service.seal(&scope, &"private path").unwrap();
        assert_eq!(
            service.open::<String>(&scope, &token).unwrap(),
            "private path"
        );
        assert!(service.open::<String>(&other, &token).is_err());
        assert!(Cursors::default().open::<String>(&scope, &token).is_err());
        assert!(service
            .open_at::<String>(&scope, &token, service.started.elapsed() + TTL)
            .unwrap_err()
            .starts_with("expired_cursor"));
    }

    #[tokio::test]
    async fn cancellation_releases_admission_and_repeated_calls_are_bounded() {
        let service = Cursors::default();
        let b = Binding {
            identity: [0; 32],
            scope: [0; 32],
        };
        let first = service.admit_at(&b, 1).unwrap();
        let future = async {
            let _slot = service.admit_at(&b, 1).unwrap();
            assert!(service.admit_at(&b, 1).is_err());
            std::future::pending::<()>().await;
        };
        assert!(tokio::time::timeout(Duration::from_millis(5), future)
            .await
            .is_err());
        drop(first);
        let _slot = service.admit_at(&b, 1).unwrap();
        let mut admission = service.admission.lock().unwrap();
        assert_eq!(admission.active, 1);
        admission.requests = 480;
        drop(admission);
        assert!(service.admit_at(&b, 1).is_err());
        assert!(service.admit_at(&b, 2).is_ok());
    }
}
