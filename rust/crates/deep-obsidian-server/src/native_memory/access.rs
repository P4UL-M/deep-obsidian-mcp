//! Bind an operator-verified storage incarnation to one profile across aliases.
//! A storage lock key detects contradictory assignments but cannot prove
//! continuity after a restore or a remap. A new router requires a fresh bind.
use crate::mcp::AppState;
use deep_obsidian_control::{Action, ControlStore};
use deep_obsidian_memory::{Access, Denied, VaultId};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(super) struct Profiles {
    root: AppState,
    bindings: BTreeMap<String, VaultId>,
}

struct Request<'a> {
    profiles: &'a Profiles,
    session: &'a AppState,
    revision: u64,
}

impl Profiles {
    pub(super) fn bind(state: &AppState, bindings: &[(&str, &str)]) -> Result<Self, Denied> {
        let mut root = state.clone();
        root.native_memory = None; // Never keep the worker alive through its own policy.
        if root.access.is_some() || bindings.len() != root.router.mounts().len() {
            return Err(Denied);
        }
        let mut by_storage = BTreeMap::new();
        let mut by_id = BTreeMap::new();
        let mut by_mount = BTreeMap::new();
        for mount in root.router.mounts() {
            let (_, id) = bindings
                .iter()
                .find(|(name, _)| *name == mount.id)
                .ok_or(Denied)?;
            let storage = mount.backend.storage_id();
            if mount.id.trim().is_empty()
                || id.is_empty()
                || id.trim() != *id
                || id.chars().any(char::is_control)
                || storage.is_empty()
                || by_storage
                    .insert(storage.clone(), *id)
                    .is_some_and(|prior| prior != *id)
                || by_id
                    .insert(*id, storage.clone())
                    .is_some_and(|prior| prior != storage)
                || by_mount
                    .insert(mount.id.clone(), VaultId((*id).into()))
                    .is_some()
            {
                return Err(Denied);
            }
        }
        let profiles = Self {
            root,
            bindings: by_mount,
        };
        profiles.revision()?;
        Ok(profiles)
    }

    /// The same storage may have more than one alias. Reordering aliases
    /// must never bind old jobs or facts to a different storage incarnation.
    pub(super) fn fingerprint(&self) -> Result<[u8; 32], Denied> {
        use sha2::{Digest, Sha256};
        let mut storage = BTreeMap::new();
        for mount in self.root.router.mounts() {
            let vault = self.bindings.get(&mount.id).ok_or(Denied)?;
            storage.insert(&vault.0, mount.backend.storage_id());
        }
        let bytes = serde_json::to_vec(&storage).map_err(|_| Denied)?;
        Ok(Sha256::digest(bytes).into())
    }

    fn control(&self) -> Result<&ControlStore, Denied> {
        self.root.control.as_ref().ok_or(Denied)
    }

    /// Keep this value across provider work and check it again on handoff.
    /// Even a revoke followed by a grant of exactly the same role invalidates it.
    pub(super) fn revision(&self) -> Result<u64, Denied> {
        let control = self.control()?;
        let generation = control.revision().map_err(|_| Denied)?;
        if !control.enabled().map_err(|_| Denied)?
            || !Arc::ptr_eq(&self.root.router, &self.root.current().router)
        {
            return Err(Denied);
        }
        Ok(generation)
    }

    fn fence(&self, revision: u64) -> Result<(), Denied> {
        if self.revision()? != revision {
            return Err(Denied);
        }
        Ok(())
    }

    fn permitted(&self, session: &AppState, action: Action) -> Result<Vec<VaultId>, Denied> {
        let access = session.access.as_ref().ok_or(Denied)?;
        if !Arc::ptr_eq(&session.live, &self.root.live)
            || !Arc::ptr_eq(&access.original_router, &self.root.router)
        {
            return Err(Denied);
        }
        // Re-scope using the authenticated identity against the bound control
        // store, not a list of mounts cached when the session was opened.
        let scoped = self
            .root
            .for_principal(access.principal.clone())
            .map_err(|_| Denied)?;
        let control = self.control()?;
        let mut decisions = BTreeMap::new();
        for (mount, vault) in &self.bindings {
            let allowed = scoped.router.mounts().iter().any(|m| m.id == *mount)
                && control
                    .permits(&access.principal, mount, action)
                    .map_err(|_| Denied)?;
            if decisions
                .insert(vault, allowed)
                .is_some_and(|prior| prior != allowed)
            {
                return Err(Denied);
            }
        }
        Ok(decisions
            .into_iter()
            .filter_map(|(id, allow)| allow.then_some(id.clone()))
            .collect())
    }

    pub(super) fn read<'a>(&'a self, state: &'a AppState) -> Result<impl Access + 'a, Denied> {
        let request = Request {
            profiles: self,
            session: state,
            revision: self.revision()?,
        };
        request.readable()?;
        Ok(request)
    }

    /// Accept only an explicit mount ID. No default, path or profile fallback.
    pub(super) fn destination(&self, state: &AppState, mount: &str) -> Result<VaultId, Denied> {
        let id = self.bindings.get(mount).ok_or(Denied)?;
        let revision = self.revision()?;
        if !self.permitted(state, Action::Write)?.contains(id)
            || !self.permitted(state, Action::Read)?.contains(id)
        {
            return Err(Denied);
        }
        self.fence(revision)?;
        Ok(id.clone())
    }

    /// The worker receives the persisted internal user ID, never a login name.
    /// The caller also fences the revision across the whole lease and inference.
    pub(super) fn write(&self, vault: &VaultId, actor: &str) -> bool {
        self.check_writer(vault, actor).is_ok()
    }

    fn check_writer(&self, vault: &VaultId, actor: &str) -> Result<(), Denied> {
        let revision = self.revision()?;
        let control = self.control()?;
        // get_user also accepts names. Require an exact immutable identity.
        let user = control.get_user(actor).map_err(|_| Denied)?.ok_or(Denied)?;
        if user.id != actor {
            return Err(Denied);
        }
        let mut found = false;
        for (mount, profile) in &self.bindings {
            if profile == vault {
                found = true;
                let role = control
                    .role(actor, mount)
                    .map_err(|_| Denied)?
                    .ok_or(Denied)?;
                if !role.permits(Action::Read) || !role.permits(Action::Write) {
                    return Err(Denied);
                }
            }
        }
        if !found {
            return Err(Denied);
        }
        self.fence(revision)
    }
}

impl Access for Request<'_> {
    fn readable(&self) -> Result<Vec<VaultId>, Denied> {
        self.profiles.fence(self.revision)?;
        let ids = self.profiles.permitted(self.session, Action::Read)?;
        self.profiles.fence(self.revision)?;
        Ok(ids)
    }
}
