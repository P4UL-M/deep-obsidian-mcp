//! Offline trial at the same principal boundary used by the note dispatcher.
//! The operator supplies verified incarnations. A storage lock key alone cannot
//! prove continuity across restores, path reuse or a new routing generation.
#[path = "native_memory.rs"]
mod native_memory;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use super::{AppState, Fixture, Role};
use async_trait::async_trait;
use deep_obsidian_backend::VaultRouter;
use deep_obsidian_control::Action;
use deep_obsidian_memory::*;

struct Profiles {
    router: Arc<VaultRouter>,
    bindings: BTreeMap<String, VaultId>,
}

impl Profiles {
    // All aliases must be accounted for. The storage key is used only to
    // detect contradictory mappings, never as the durable vault identifier.
    fn bind(state: &AppState, bindings: &[(&str, &str)]) -> Result<Self, Denied> {
        let state = state.current();
        if state.access.is_some() || bindings.len() != state.router.mounts().len() {
            return Err(Denied);
        }
        let mut by_storage = BTreeMap::new();
        let mut by_id = BTreeMap::new();
        let mut by_mount = BTreeMap::new();
        for mount in state.router.mounts() {
            let (_, id) = bindings
                .iter()
                .find(|(name, _)| *name == mount.id)
                .ok_or(Denied)?;
            if id.is_empty() {
                return Err(Denied);
            }
            let storage = mount.backend.storage_id();
            if by_storage
                .insert(storage.clone(), *id)
                .is_some_and(|prior| prior != *id)
                || by_id
                    .insert(*id, storage.clone())
                    .is_some_and(|prior| prior != storage)
            {
                return Err(Denied);
            }
            by_mount.insert(mount.id.clone(), VaultId((*id).into()));
        }
        Ok(Self {
            router: state.router,
            bindings: by_mount,
        })
    }
}

struct Audience<'a> {
    profiles: &'a Profiles,
    session: &'a AppState,
    recipient: Option<&'a AppState>,
}

// The restricted router supplies live capability checks. A request also
// holds the control generation across principals and provider work to catch
// a revoke followed by a grant with exactly the same set of readable IDs.
struct Request<'a> {
    audience: &'a Audience<'a>,
    revision: u64,
}

impl Audience<'_> {
    fn revision(&self) -> Result<u64, Denied> {
        self.session
            .control
            .as_ref()
            .ok_or(Denied)?
            .revision()
            .map_err(|_| Denied)
    }

    fn request(&self) -> Result<Request<'_>, Denied> {
        Ok(Request {
            audience: self,
            revision: self.revision()?,
        })
    }

    fn permitted(&self, session: &AppState, action: Action) -> Result<BTreeSet<VaultId>, Denied> {
        let principal = &session.access.as_ref().ok_or(Denied)?.principal;
        let scoped = session
            .for_principal(principal.clone())
            .map_err(|_| Denied)?;
        let router = &scoped.access.as_ref().ok_or(Denied)?.original_router;
        if !Arc::ptr_eq(router, &self.profiles.router) {
            return Err(Denied);
        }
        let control = scoped.control.as_ref().ok_or(Denied)?;
        let mut decisions = BTreeMap::new();
        for mount in router.mounts() {
            let vault = &self.profiles.bindings[&mount.id];
            let allowed = scoped.router.mounts().iter().any(|m| m.id == mount.id)
                && control
                    .permits(principal, &mount.id, action)
                    .map_err(|_| Denied)?;
            if decisions
                .insert(vault.clone(), allowed)
                .is_some_and(|prior| prior != allowed)
            {
                return Err(Denied);
            }
        }
        Ok(decisions
            .into_iter()
            .filter_map(|(id, grant)| grant.then_some(id))
            .collect())
    }

    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        self.request()?.readable()
    }

    fn destination(&self, selected: &VaultId) -> Result<(), Denied> {
        let request = self.request()?;
        if self
            .permitted(self.session, Action::Write)?
            .contains(selected)
            && request.readable()?.contains(selected)
        {
            Ok(())
        } else {
            Err(Denied)
        }
    }
}

impl Access for Request<'_> {
    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        if self.audience.revision()? != self.revision {
            return Err(Denied);
        }
        let mut ids = self
            .audience
            .permitted(self.audience.session, Action::Read)?;
        if let Some(other) = self.audience.recipient {
            let allowed = self.audience.permitted(other, Action::Read)?;
            ids.retain(|id| allowed.contains(id));
        }
        if self.audience.revision()? != self.revision {
            return Err(Denied);
        }
        Ok(ids.into_iter().collect())
    }
}

const BINDINGS: &[(&str, &str)] = &[("paul", "v1"), ("laura", "v2"), ("shared", "v3")];

#[tokio::test]
async fn reject_ambiguous_bindings_and_reuse_of_mount_ids_by_other_storage() {
    let f = Fixture::new(Role::Reader).await;
    assert!(Profiles::bind(&f.state, &BINDINGS[..2]).is_err());
    assert!(Profiles::bind(
        &f.state,
        &[("paul", "v1"), ("laura", "v1"), ("shared", "v3")]
    )
    .is_err());
    let profiles = Profiles::bind(&f.state, BINDINGS).unwrap();
    let other = Fixture::new(Role::Reader).await;
    let session = other.as_paul();
    assert!(Audience {
        profiles: &profiles,
        session: &session,
        recipient: None
    }
    .readable()
    .is_err());
}

#[tokio::test]
async fn read_all_including_shared_write_one_and_intersect_before_delegation() {
    let f = Fixture::new(Role::Reader).await;
    let profiles = Profiles::bind(&f.state, BINDINGS).unwrap();
    let a = f.as_paul();
    let b = f.as_laura();
    let audience = Audience {
        profiles: &profiles,
        session: &a,
        recipient: None,
    };
    let member = Audience {
        session: &b,
        ..audience
    };
    let task = Audience {
        recipient: Some(&b),
        ..audience
    };
    let shared = VaultId("v3".into());
    assert_eq!(
        audience.readable().unwrap(),
        [VaultId("v1".into()), shared.clone()]
    );
    assert_eq!(
        member.readable().unwrap(),
        [VaultId("v2".into()), shared.clone()]
    );
    assert_eq!(task.readable().unwrap(), std::slice::from_ref(&shared));
    assert!(task.destination(&VaultId("v1".into())).is_err());
    audience.destination(&shared).unwrap();
    assert!(member.destination(&shared).is_err());
    let control = f.state.control.as_ref().unwrap();
    control
        .grant("laura", "shared", Role::Editor, &["shared".into()])
        .unwrap();
    member.destination(&shared).unwrap();
    control.revoke("laura", "shared").unwrap();
    assert!(task.readable().unwrap().is_empty());
    assert!(member.destination(&shared).is_err());
    control.rotate_password("laura").unwrap();
    assert!(member.readable().is_err());
    assert!(Audience {
        session: &f.state,
        ..audience
    }
    .readable()
    .is_err());
}

struct Revoke<'a> {
    restore: bool,
    state: &'a AppState,
    calls: Mutex<Vec<VaultId>>,
}

#[async_trait]
impl FactProvider for Revoke<'_> {
    async fn recall(&self, vault: &VaultId, _: &Query, _: usize) -> Result<Page, Unavailable> {
        self.calls.lock().unwrap().push(vault.clone());
        self.state
            .control
            .as_ref()
            .unwrap()
            .revoke("laura", "shared")
            .unwrap();
        if self.restore {
            self.state
                .control
                .as_ref()
                .unwrap()
                .grant("laura", "shared", Role::Reader, &["shared".into()])
                .unwrap();
        }
        Ok(Page {
            facts: vec![],
            partial: false,
        })
    }
}

#[tokio::test]
async fn live_revocation_fences_the_response_even_in_an_existing_session() {
    let f = Fixture::new(Role::Reader).await;
    let profiles = Profiles::bind(&f.state, BINDINGS).unwrap();
    let session = f.as_laura();
    let access = Audience {
        profiles: &profiles,
        session: &session,
        recipient: None,
    };
    for restore in [true, false] {
        let provider = Revoke {
            restore,
            state: &f.state,
            calls: Mutex::default(),
        };
        let query = Query {
            query: "synthetic".into(),
            project_id: None,
            known_at: 0,
            valid_at: 0,
        };
        let shared = VaultId("v3".into());
        assert_eq!(
            recall(
                &provider,
                &access.request().unwrap(),
                None,
                &query,
                Some(std::slice::from_ref(&shared)),
                1024
            )
            .await,
            Err(RecallError::Denied)
        );
        assert_eq!(
            *provider.calls.lock().unwrap(),
            std::slice::from_ref(&shared)
        );
    }
    assert_eq!(access.readable().unwrap(), [VaultId("v2".into())]);
}
