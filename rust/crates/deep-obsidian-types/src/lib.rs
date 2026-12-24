use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// Config keys this build does not know, kept verbatim so a load→save round trip
/// cannot delete them.
///
/// # The failure this prevents
///
/// A config written by a NEWER build names fields this one has never heard of. Every
/// writer in the CLI (`setup-service`, the wizard) goes through
/// `to_persisted_config` → `write_config_file`, which serializes the struct — so
/// without retention a single `setup-service --overwrite` under an older binary
/// silently deletes the newer build's settings, and the user's only clue is that the
/// feature stopped working after a downgrade.
///
/// # Where it applies
///
/// On the two structs a user's file is shaped like at the level a new key can appear
/// WITHOUT changing the meaning of the surrounding ones: [`PersistedServiceConfig`]
/// (top level) and [`MountConfig`] (per mount entry). Those two cover every key an
/// operator writes by hand at the level a version skew is likely to add one.
///
/// # Where it does not, and what that costs
///
/// Two other groups behave differently, and neither is changed by this mechanism:
///
/// * **Sections with `deny_unknown_fields`** — [`EmbeddingConfigInput`] and the
///   chunking knobs. They FAIL CLOSED: an unrecognized key is an error naming the
///   field, which is right for a section where a typo would silently change how
///   content is embedded rather than merely add a setting.
/// * **[`MountBackendConfig`]'s variants** — permissive, and an unrecognized key is
///   DROPPED. That is pre-existing behaviour, not a choice made here, and it cannot be
///   fixed by either mechanism today: the enum is internally tagged (`kind`), and
///   serde supports neither `flatten` nor `deny_unknown_fields` on an internally
///   tagged variant that also has a `#[serde(default)]` field — which every variant
///   here does. So a *backend-level* key from a newer build is still lost on rewrite.
///   Pinned by a test in `deep-obsidian-config` so the gap is recorded rather than
///   assumed closed; closing it needs the enum to become externally tagged, which is a
///   breaking config change.
pub type UnknownFields = Map<String, Value>;

/// True when there is nothing to retain. Used as serde's `skip_serializing_if` so a
/// config that never carried an unknown key serializes byte-identically to before.
pub fn unknown_fields_is_empty(unknown: &UnknownFields) -> bool {
    unknown.is_empty()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportMode {
    Stdio,
    Http,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StdioMode {
    Auto,
    Newline,
    Framed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HttpConfig {
    pub host: String,
    pub port: u16,
    pub mcp_path: String,
    pub health_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_origin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HttpConfigInput {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub mcp_path: Option<String>,
    pub health_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_origin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AutoReindexConfig {
    pub enabled: bool,
    pub debounce_ms: u64,
    pub interval_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AutoReindexConfigInput {
    pub enabled: Option<bool>,
    pub debounce_ms: Option<u64>,
    pub interval_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum EmbeddingProvider {
    #[default]
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SecretRef {
    OsKeyring { service: String, account: String },
    EncryptedFile { id: String },
}

/// Optional process-wide admission policy for one embedding resource group.
/// Unset maxInFlight adds no global concurrency limit, for every provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmbeddingSchedulingConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_in_flight: Option<usize>,
    #[serde(default = "default_interactive_burst")]
    pub interactive_burst: usize,
    #[serde(default = "default_embedding_queue_capacity")]
    pub queue_capacity: usize,
    #[serde(default = "default_interactive_wait_timeout_ms")]
    pub interactive_wait_timeout_ms: u64,
    #[serde(default = "default_background_batch_size")]
    pub background_batch_size: usize,
}

fn default_interactive_burst() -> usize {
    8
}
fn default_embedding_queue_capacity() -> usize {
    128
}
fn default_interactive_wait_timeout_ms() -> u64 {
    5_000
}
fn default_background_batch_size() -> usize {
    1
}

impl Default for EmbeddingSchedulingConfig {
    fn default() -> Self {
        Self {
            group: None,
            max_in_flight: None,
            interactive_burst: 8,
            queue_capacity: 128,
            interactive_wait_timeout_ms: 5_000,
            background_batch_size: 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<EmbeddingProvider>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<SecretRef>,
    /// Context token override. When unset, discover the backend/model context
    /// automatically; input and character budgets are derived from this value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<usize>,
    /// Optional query-side task instruction for instruction-tuned embedding models
    /// (e.g. qwen3-embedding). Explicit user override; when unset an auto-default is
    /// applied at runtime for recognized instruct models. Query-side only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_instruction: Option<String>,
    /// Maximum parallel text embedding requests (4 when unset).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<usize>,
    /// Per-request text embedding timeout in seconds (60 when unset).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// Optional shared provider-independent scheduling policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduling: Option<EmbeddingSchedulingConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmbeddingConfigInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<EmbeddingProvider>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<SecretRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_instruction: Option<String>,
    /// Maximum parallel text embedding requests (4 when unset).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<usize>,
    /// Per-request text embedding timeout in seconds (60 when unset).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// Optional shared provider-independent scheduling policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduling: Option<EmbeddingSchedulingConfig>,
}

/// Additive single-owner OAuth authority, enabled by the presence of `auth.oauth`.
/// The shared owner secret remains in the existing secret store, never in this config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthConfig {
    /// Canonical public origin, HTTPS except for loopback development.
    pub issuer_url: String,
    #[serde(default = "default_oauth_token_ttl")]
    pub access_token_ttl_seconds: u64,
    /// Absolute authorization lifetime; zero disables refresh tokens.
    #[serde(default = "default_oauth_refresh_ttl")]
    pub refresh_token_ttl_seconds: u64,
}

pub fn default_oauth_token_ttl() -> u64 {
    3600
}

pub fn default_oauth_refresh_ttl() -> u64 {
    30 * 24 * 3600
}

/// Shared bearer authentication with optional OAuth. Omitting OAuth preserves legacy behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AuthConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthConfig>,
    /// When true, `/mcp` requires a matching `Authorization: Bearer` token;
    /// `PUT /upload` always requires an upload-specific credential.
    pub enabled: bool,
    /// Reference to the stored bearer token. Resolved at startup through the
    /// shared secret store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_ref: Option<SecretRef>,
    /// Browser `Origin` values permitted to reach the protected routes. Empty
    /// means any request that sends an `Origin` header is rejected (DNS-rebinding
    /// protection); non-browser clients that omit `Origin` are always allowed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_origins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AuthConfigInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_ref: Option<SecretRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_origins: Option<Vec<String>>,
}

/// Where one mount's content actually lives.
///
/// Tagged by `kind` so a new provider is a purely additive change: adding
/// `{"kind": "couchdb", ...}` neither renames nor reshapes the existing variant,
/// and an old binary reading a new config fails with "unknown variant" rather
/// than silently mis-parsing. Every variant is expected to carry its own
/// connection shape; nothing is hoisted to the mount level except `id` and
/// `mountAt`, which are provider-independent by definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
// The couchdb variant is much larger than the filesystem one (a connection shape and
// two secret references against two paths). Boxing it to equalize them is refused:
// this enum is deserialized once per mount at startup and lives in a `Vec` of at most
// a handful of entries, so its size is not a cost anywhere, while an indirection would
// complicate every `match` arm and the serde round trip for nothing.
#[allow(clippy::large_enum_variant)]
pub enum MountBackendConfig {
    /// A vault rooted at a local directory. `vaultPath` accepts `~` just like the
    /// top-level `vaultPath` does.
    ///
    /// The per-variant `rename_all` is required: on a tagged enum the container
    /// attribute renames VARIANTS, not their fields.
    #[serde(rename_all = "camelCase")]
    Filesystem {
        vault_path: PathBuf,
        /// Where this mount's search index lives.
        ///
        /// For the ROOT mount it is the fallback when the top-level `indexDir` is
        /// unset. For a non-root mount it overrides the derived default,
        /// `<root indexDir>/mounts/<id>` — see
        /// `deep_obsidian_config::default_mount_index_dir` for why that default is
        /// keyed by mount id and cannot collide with any other mount's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index_dir: Option<PathBuf>,
    },
    /// A read-only Self-hosted LiveSync vault in CouchDB, reached through the
    /// supervised Node sidecar (`sidecar/livesync-sidecar`).
    ///
    /// # Why there is no plaintext password field
    ///
    /// Mirrors [`EmbeddingConfig::api_key_ref`] and [`AuthConfig::token_ref`]: a
    /// secret is only ever a [`SecretRef`] pointing at the OS keyring or the
    /// encrypted secrets file, never a literal. That is what makes
    /// `redact_config` an identity function — the persisted config has nothing
    /// secret in it to redact. `username` is deliberately plaintext: a CouchDB
    /// user name is an identifier, not a credential, exactly like `baseUrl` on
    /// the embedding config.
    ///
    /// `url` is validated to carry no userinfo (`https://user:pw@host`), because
    /// it is rendered verbatim by `doctor` and `print-config`.
    #[serde(rename_all = "camelCase")]
    Couchdb {
        /// CouchDB server origin WITHOUT the database path, e.g.
        /// `https://couch.example`. Must not contain userinfo.
        url: String,
        /// The LiveSync database name.
        database: String,
        /// CouchDB user name. Not a secret; see the variant docs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
        /// Reference to the stored CouchDB password. Resolved at backend
        /// construction and handed to the sidecar only through `initialize`.
        password_ref: SecretRef,
        /// End-to-end-encryption material, when the vault is encrypted or has
        /// path obfuscation enabled.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        e2ee: Option<CouchdbE2eeConfig>,
        /// Explicit path to the built sidecar bundle. When unset the backend
        /// falls back to `DEEP_OBSIDIAN_LIVESYNC_SIDECAR` and then to a
        /// bundled-relative default; see
        /// `deep_obsidian_backend::sidecar::locate_sidecar_bundle`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sidecar_path: Option<PathBuf>,
        /// Where this mount's search index lives. Defaults to
        /// `<root indexDir>/mounts/<id>`, exactly as for a filesystem mount.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index_dir: Option<PathBuf>,
        /// Chunking / hashing knobs forwarded verbatim to the sidecar's
        /// `initialize.options`. These must match how the vault was written.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        options: Option<CouchdbOptions>,
        /// Whether this mount accepts writes. **Defaults to `false`.**
        ///
        /// # Why this is per-mount and not another experimental flag
        ///
        /// `experimental.couchdbVaults` answers "may this build talk to CouchDB at
        /// all", which is a question about the backend's maturity and is the same
        /// answer for every mount. Writability answers "may the agent edit THIS
        /// vault", which is a question about one vault's role — a user may well want
        /// a writable scratch vault and a read-only archive in the same table, and a
        /// single global flag could not express that.
        ///
        /// The two therefore compose rather than duplicate: `couchdbVaults` gates
        /// the mount existing, `writable` gates it being written. A writable mount
        /// needs both, and `false` by default means every existing config keeps
        /// exactly the read-only behaviour it has today.
        ///
        /// Setting it is what makes the mount's sidecar initialize `read-write`;
        /// nothing else in the process can unlock a write.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        writable: bool,
    },
    /// A shared, Markdown-only corpus stored as records in an Algolia index.
    ///
    /// # What this backend is, and is not
    ///
    /// The index IS the vault: there is no local mirror of the corpus and no
    /// intention of building one, which is what makes a mount joinable by several
    /// participants at once. Notes are stored as one small `note` record (metadata
    /// plus the head-version pointer) and one `chunk` record per chunk of the
    /// current version; a read reassembles the body from the chunks.
    ///
    /// Consequently it holds **Markdown only**. Binary attachments have no record
    /// shape here, so reads, writes and out-of-band uploads of one are refused with
    /// a message that says exactly that — see
    /// `deep_obsidian_backend::ALGOLIA_NO_BINARY_MESSAGE`.
    ///
    /// # Why there is no plaintext key field
    ///
    /// Identical to the couchdb variant's reasoning: a secret is only ever a
    /// [`SecretRef`], never a literal, which is what keeps `redact_config` an
    /// identity function. `appId` and `indexName` are identifiers, not credentials,
    /// exactly like `username` on the couchdb variant.
    ///
    /// `baseUrl` is validated to carry no userinfo, because it is rendered verbatim
    /// by `doctor` and `print-config`.
    #[serde(rename_all = "camelCase")]
    Algolia {
        /// Algolia application id, e.g. `ABC1234XYZ`. Not a secret.
        app_id: String,
        /// The main index holding the corpus. Its `_history` sibling is derived
        /// from this name and provisioned lazily on the first supersession.
        index_name: String,
        /// Reference to the stored Algolia API key. Resolved at backend
        /// construction; see the variant docs.
        api_key_ref: SecretRef,
        /// Override for the REST endpoint (`https://{appId}.algolia.net` by
        /// default). Exists so a test, a demo or a proxy can be pointed at;
        /// must not contain userinfo.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_url: Option<String>,
        /// Whether this mount accepts writes. **Defaults to `false`**, for the
        /// same reason it does on the couchdb variant: `experimental.algoliaVaults`
        /// gates the mount existing, `writable` gates it being written, and a user
        /// may well want one writable shared wiki and one read-only mirror in the
        /// same table.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        writable: bool,
        /// Who this participant is in the shared corpus's audit trail. Lands on
        /// every record this mount writes, so several people writing one index can
        /// tell whose version they are looking at.
        ///
        /// Defaults to `<user>@unknown`; see
        /// `deep_obsidian_backend::algolia::default_participant_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant_id: Option<String>,
        /// Bounded local cache of hydrated note bodies.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache: Option<AlgoliaCacheConfig>,
        /// How much version history to keep per note.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retention: Option<AlgoliaRetentionConfig>,
        /// Where this mount's *cache* lives. There is no local search index for an
        /// Algolia mount (see the variant docs), so this directory holds the
        /// hydrated-note cache only. Defaults to `<root indexDir>/mounts/<id>`,
        /// exactly as for every other mount kind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index_dir: Option<PathBuf>,
    },
}

impl MountBackendConfig {
    /// The provider name, matching the serde tag.
    pub fn kind_name(&self) -> &'static str {
        match self {
            MountBackendConfig::Filesystem { .. } => "filesystem",
            MountBackendConfig::Couchdb { .. } => "couchdb",
            MountBackendConfig::Algolia { .. } => "algolia",
        }
    }

    /// Where this mount's content lives, as one operator-facing string with **no
    /// secret in it**.
    ///
    /// The single source for every place that has to name a mount's location:
    /// `doctor`'s per-mount lines, `doctor`'s and `setup-service`'s `vault:` line, and
    /// the health / readiness / vault-overview `vaultPath` field. Before a remote
    /// backend could be the ROOT mount those were two unrelated renderings — a path
    /// for the root, a provider string per mount — and they can no longer be, because
    /// the root's location may now be a url.
    ///
    /// # Why printing this verbatim is safe
    ///
    /// Nothing here is a credential and nothing here is even a secret IDENTIFIER:
    ///
    /// * a filesystem mount renders its `vaultPath`, exactly as the top-level
    ///   `vaultPath` has always been rendered — **byte for byte**, which is what keeps
    ///   every legacy config's `doctor` output and health payload unchanged;
    /// * a couchdb mount renders `url/database`, and `url` is validated at config load
    ///   to carry no `user:password@` userinfo
    ///   ([`deep_obsidian_config::ConfigError::CouchdbUrlHasUserinfo`]);
    /// * an algolia mount renders `appId/indexName` plus an explicit `baseUrl`, which
    ///   is validated the same way
    ///   ([`deep_obsidian_config::ConfigError::AlgoliaBaseUrlHasUserinfo`]).
    ///
    /// `passwordRef` / `apiKeyRef` are deliberately absent: they are not secret, but a
    /// keyring service name is noise in a line an operator reads to find out where
    /// their vault is.
    ///
    /// # Why the `(read-only)` marker is NOT here
    ///
    /// Writability is a property of the mount, not of its location, and only
    /// `doctor`'s per-mount line reports it. Appending it here would have put
    /// `(read-only)` into the health payload's `vaultPath` — a field consumers read as
    /// a location — so the marker stays at that one call site.
    pub fn location(&self) -> String {
        match self {
            MountBackendConfig::Filesystem { vault_path, .. } => vault_path.display().to_string(),
            MountBackendConfig::Couchdb { url, database, .. } => format!("{url}/{database}"),
            MountBackendConfig::Algolia {
                app_id,
                index_name,
                base_url,
                ..
            } => format!(
                "{app_id}/{index_name}{}",
                match base_url {
                    Some(base_url) => format!(" via {base_url}"),
                    None => String::new(),
                }
            ),
        }
    }

    /// The local directory this mount reads, or `None` for a backend that has none.
    ///
    /// The one predicate that separates "there is a filesystem here" from "there is
    /// not", so callers stop pattern-matching the variant to find out.
    pub fn local_vault_path(&self) -> Option<&Path> {
        match self {
            MountBackendConfig::Filesystem { vault_path, .. } => Some(vault_path),
            MountBackendConfig::Couchdb { .. } | MountBackendConfig::Algolia { .. } => None,
        }
    }
}

/// Bounded LRU cache of hydrated note bodies for an Algolia mount.
///
/// The cache is never a write buffer: a write pushes upstream first and only then
/// updates the cache, so a crash can lose a cache entry but never a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlgoliaCacheConfig {
    /// Byte budget for cached bodies. Defaults to
    /// `deep_obsidian_backend::algolia::DEFAULT_CACHE_MAX_BYTES`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// Mount-relative path prefixes exempt from eviction. Pinned entries still
    /// count against `maxBytes`, so pinning more than the budget is a
    /// configuration mistake rather than an unbounded cache.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_prefixes: Vec<String>,
}

/// How much version history one note keeps on an Algolia mount.
///
/// The rule is a floor UNIONED with a ceiling, never an intersection: keep the
/// `minVersions` most recent versions PLUS anything younger than `maxAgeDays`. A
/// note nobody has touched in a year therefore still has its last few versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlgoliaRetentionConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_versions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_days: Option<u64>,
}

/// E2EE material for a LiveSync vault. Both passphrases are [`SecretRef`]s for
/// the same reason the CouchDB password is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CouchdbE2eeConfig {
    /// Reference to the vault's end-to-end-encryption passphrase.
    pub passphrase_ref: SecretRef,
    /// Reference to the path-obfuscation passphrase. Set only when the vault
    /// has path obfuscation enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obfuscate_passphrase_ref: Option<SecretRef>,
}

/// Tuning knobs mirroring the sidecar's `InitializeOptions` one-for-one.
///
/// Every field is optional and omitted when unset, so an unset section forwards
/// nothing and the sidecar applies upstream's own defaults. Deliberately
/// `deny_unknown_fields`: a typo'd chunking knob would silently change how
/// content is reassembled, which is exactly the class of bug that must fail loudly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CouchdbOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_chunk_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_chunk_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash_alg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_eden: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_compression: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle_filename_case_sensitive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_splitter_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2ee_algorithm: Option<String>,
    /// Per-HTTP-request timeout applied to the sidecar's CouchDB transport.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_ms: Option<u64>,
}

/// One mount in the vault's logical namespace.
///
/// The same type serves the input, persisted, and resolved forms: the only
/// normalization a mount needs is `mountAt` canonicalization and `~` expansion,
/// and both are idempotent, so a second pass over an already-resolved mount is a
/// no-op. That keeps `print-config` a true round trip instead of a lossy
/// re-render.
///
/// # Why this is `PartialEq` but not `Eq`
///
/// [`Self::recall_weight`] is an `f64`, and claiming total equality over a type that
/// can hold a NaN would be a false promise. The same reasoning already applies to
/// `RecallResponse` in the backend crate. Nothing keyed a config by identity, so the
/// three config wrappers that contain a mount table dropped `Eq` with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountConfig {
    /// Stable, user-chosen identifier. Surfaces in error messages and in
    /// `vault_info`, so it is restricted to a conservative slug (see
    /// `deep-obsidian-config`).
    pub id: String,
    /// Logical vault-relative folder prefix this mount appears at. `""` is the
    /// vault root. Stored without leading or trailing slashes, forward slashes
    /// only; `"/"` and `"/Team/"` both normalize to `""` and `"Team"`.
    #[serde(default)]
    pub mount_at: String,
    pub backend: MountBackendConfig,
    /// This mount's per-list weight in FEDERATED recall's weighted Reciprocal Rank
    /// Fusion: the mount's rank-`r` candidate contributes `recallWeight / (60 + r)`
    /// to the fused score. `None` means the default 1.0, i.e. unweighted fusion in
    /// which every mount's rank-`r` hit is worth exactly the same.
    ///
    /// # What it is NOT
    ///
    /// It does not scale a SCOPED search's scores: a scoped query is answered by one
    /// backend's own ranking, and multiplying that ordering by a constant changes
    /// nothing. It only ever breaks ties BETWEEN mounts, which is the only place a
    /// cross-mount preference has any meaning.
    ///
    /// Validated finite and strictly positive (see `deep-obsidian-config`): zero would
    /// silently remove a mount from every federated answer while leaving it listed as
    /// healthy, and a negative weight would rank a mount's best hit below its worst.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall_weight: Option<f64>,
    /// Per-mount keys this build does not know. See [`UnknownFields`].
    ///
    /// Retained here rather than only at the top level because this same type serves
    /// the persisted and resolved forms, so a mount-level unknown survives the whole
    /// load → normalize → save path with no extra plumbing.
    #[serde(flatten, default, skip_serializing_if = "unknown_fields_is_empty")]
    pub unknown: UnknownFields,
}

/// Opt-in flags for behaviour that is not yet stable.
///
/// Deliberately WITHOUT `deny_unknown_fields`: a config written by a newer build
/// that names a flag this build has never heard of must still load, because the
/// flags themselves are expected to churn and disappear. Unknown flags are
/// dropped, which is the correct reading of "a feature this build does not have".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExperimentalConfig {
    /// Required to resolve a config with anything other than a single root mount.
    #[serde(default)]
    pub multi_vault: bool,
    /// Required to resolve a config declaring a `couchdb` mount.
    ///
    /// Separate from [`Self::multi_vault`] even though a couchdb mount always
    /// implies a multi-mount table this slice (couchdb cannot be the root mount):
    /// the two flags gate different risks. `multiVault` is about routing across
    /// several vaults; `couchdbVaults` is about a read-only backend that
    /// supervises a Node child process and reads a format owned by a
    /// community plugin. Retiring one must not silently retire the other.
    #[serde(default)]
    pub couchdb_vaults: bool,
    /// Required to resolve a config declaring an `algolia` mount.
    ///
    /// Its own flag for the same reason `couchdbVaults` is: the risk it gates is
    /// specific to this backend. An Algolia mount sends note bodies to a hosted
    /// third-party service and, when `writable`, is a corpus SEVERAL people write
    /// concurrently — neither of which is what `multiVault` is about.
    #[serde(default)]
    pub algolia_vaults: bool,
}

impl ExperimentalConfig {
    /// True when no flag is set, i.e. the section carries no information and can
    /// be omitted from a persisted config.
    pub fn is_default(&self) -> bool {
        self == &ExperimentalConfig::default()
    }
}

/// One user-facing setting, with independently calibrated retrieval coefficients.
/// Absent in configurations means classic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FreshnessLevel {
    Disabled,
    Low,
    #[default]
    Classic,
    High,
}

impl FreshnessLevel {
    pub fn is_classic(&self) -> bool {
        *self == Self::Classic
    }
    pub fn is_disabled(&self) -> bool {
        *self == Self::Disabled
    }
    pub fn semantic_weight(self) -> f64 {
        match self {
            Self::Disabled => 0.,
            Self::Low => 0.01,
            Self::Classic => 0.02,
            Self::High => 0.05,
        }
    }
    pub fn keyword_weight(self) -> f64 {
        match self {
            Self::Disabled => 0.,
            Self::Low => 0.01,
            Self::Classic => 0.03,
            Self::High => 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ServiceConfigInput {
    pub vault_path: Option<PathBuf>,
    /// Explicit mount table. Mutually exclusive with `vault_path`; see
    /// `deep-obsidian-config::normalize_service_config`.
    pub mounts: Option<Vec<MountConfig>>,
    pub experimental: Option<ExperimentalConfig>,
    pub index_dir: Option<PathBuf>,
    pub transport: Option<TransportMode>,
    pub stdio_mode: Option<StdioMode>,
    pub http: Option<HttpConfigInput>,
    pub auto_reindex: Option<AutoReindexConfigInput>,
    pub embedding: Option<EmbeddingConfigInput>,
    pub artifact_embedding: Option<EmbeddingConfigInput>,
    pub auth: Option<AuthConfigInput>,
    /// See [`ResolvedServiceConfig::federated_rerank`]. `None` means the default (enabled).
    pub federated_rerank: Option<bool>,
    pub freshness: Option<FreshnessLevel>,
    pub config_file_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersistedServiceConfig {
    pub vault_path: Option<PathBuf>,
    /// Omitted entirely for a legacy `vaultPath`-only config, so saving one back
    /// leaves it legacy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mounts: Option<Vec<MountConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experimental: Option<ExperimentalConfig>,
    pub index_dir: Option<PathBuf>,
    pub transport: Option<TransportMode>,
    pub stdio_mode: Option<StdioMode>,
    pub http: Option<HttpConfigInput>,
    pub auto_reindex: Option<AutoReindexConfigInput>,
    pub embedding: Option<EmbeddingConfigInput>,
    pub artifact_embedding: Option<EmbeddingConfigInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthConfigInput>,
    /// Omitted when unset, so a config that never mentioned it stays that way through a
    /// save/load round trip.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub federated_rerank: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freshness: Option<FreshnessLevel>,
    /// Top-level keys this build does not know. See [`UnknownFields`].
    ///
    /// This is the struct a config FILE is parsed into (`read_config_file`) as well as
    /// the one written back (`write_config_file`), so capturing unknowns here covers
    /// the read half of the round trip. The write half needs the CLI to carry them
    /// across `to_persisted_config`, which rebuilds this struct from the resolved
    /// config and therefore cannot know them — see `carry_unknown_fields`.
    #[serde(flatten, default, skip_serializing_if = "unknown_fields_is_empty")]
    pub unknown: UnknownFields,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedServiceConfig {
    /// The ROOT mount's LOCAL vault directory, when it has one.
    ///
    /// `Some` for a filesystem root — which is every legacy `vaultPath` config and
    /// every mount table whose `mountAt: ""` entry is a filesystem backend — and it
    /// then carries exactly the path it always carried, resolved by exactly the same
    /// code. `None` when the root mount is a couchdb or algolia backend, because such
    /// a vault has no local directory at all.
    ///
    /// # Why `Option` rather than a `RootLocation` enum
    ///
    /// The question every consumer actually asks is "is there a directory here?", and
    /// an `Option<PathBuf>` asks it in the type. The alternative — an enum carrying the
    /// remote's url or app id — would duplicate what the root mount's own
    /// [`MountBackendConfig`] already holds, and the two copies could disagree. The
    /// callers that need to NAME a remote root (doctor, health) read
    /// [`MountBackendConfig::location`] off the mount table instead, which is where
    /// that information lives.
    ///
    /// # The invariant
    ///
    /// `mounts.is_empty()` ⇒ `vault_path.is_some()`. A legacy config's root mount is
    /// implicit and its only expression is this field, so a rootless legacy config
    /// cannot exist; `normalize_service_config` is the gate that guarantees it, and
    /// [`ResolvedServiceConfig::mount_table`] is the one place that relies on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_path: Option<PathBuf>,
    /// The mount table AS DECLARED, normalized.
    ///
    /// Empty means the config declared no `mounts` at all — i.e. it is a legacy
    /// `vaultPath` config whose single root mount is implicit. Reading this field
    /// directly is almost always wrong; use [`ResolvedServiceConfig::mount_table`],
    /// which materializes the implicit root mount so callers see one shape.
    ///
    /// The distinction is kept only so a legacy config saved back stays legacy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<MountConfig>,
    #[serde(default, skip_serializing_if = "ExperimentalConfig::is_default")]
    pub experimental: ExperimentalConfig,
    pub index_dir: PathBuf,
    pub transport: TransportMode,
    pub stdio_mode: StdioMode,
    pub http: HttpConfig,
    pub auto_reindex: AutoReindexConfig,
    pub embedding: EmbeddingConfig,
    pub artifact_embedding: EmbeddingConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    /// Whether an unscoped multi-mount recall applies the final RERANK over the fused
    /// candidate window. Defaults to `true`.
    ///
    /// # Why this defaults on, and why it is switchable at all
    ///
    /// Rank fusion alone cannot rank across mounts. Every mount's best hit scores the same
    /// `weight / (60 + 0)`, and because logical paths are namespaced no candidate is ever in
    /// two mounts' lists, so nothing is ever summed and the fused order degenerates into an
    /// interleave broken by mount id. An answer then sits at the position its own mount holds
    /// in that order, which caps achievable MRR at `H_m/m` for `m` mounts. The rerank is what
    /// makes a federated answer ranked rather than merely merged, so it is on by default.
    ///
    /// It is switchable because it is the one stage that reads candidate CONTENT and (for a
    /// hit with no stored vector) issues an embedding call. An operator who wants a federated
    /// answer with strictly no query-time embedding, or who needs to reproduce a pure-fusion
    /// ordering to compare against, can turn it off — and the payload's `rerank` field says
    /// which stage produced the order either way.
    #[serde(default = "default_federated_rerank", skip_serializing_if = "is_true")]
    pub federated_rerank: bool,
    #[serde(default, skip_serializing_if = "FreshnessLevel::is_classic")]
    pub freshness: FreshnessLevel,
    pub config_file_path: Option<PathBuf>,
}

/// The default for [`ResolvedServiceConfig::federated_rerank`].
fn default_federated_rerank() -> bool {
    true
}

/// Serde helper: skip a `bool` that is at its default of `true`, so a config that did not set
/// it does not grow the key when it is written back.
fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEndpoints {
    pub mcp: String,
    pub health: String,
}

/// Identifier given to the implicit root mount of a legacy `vaultPath` config.
/// Chosen to be a valid mount id, so a user migrating to an explicit `mounts`
/// table can keep it verbatim and nothing (ids in errors, in `vault_info`) moves.
pub const IMPLICIT_ROOT_MOUNT_ID: &str = "vault";

impl ResolvedServiceConfig {
    /// The mount table every consumer should route against.
    ///
    /// Always non-empty and always containing exactly one mount whose `mount_at`
    /// is `""`, because [`normalize_service_config`](../deep_obsidian_config/fn.normalize_service_config.html)
    /// enforces both. A legacy config yields one synthesized root mount, so a
    /// caller never has to special-case the legacy shape.
    pub fn mount_table(&self) -> Vec<MountConfig> {
        if self.mounts.is_empty() {
            return vec![MountConfig {
                recall_weight: None,
                id: IMPLICIT_ROOT_MOUNT_ID.to_string(),
                mount_at: String::new(),
                backend: MountBackendConfig::Filesystem {
                    // The one place the `mounts.is_empty() ⇒ vault_path.is_some()`
                    // invariant is relied on, and it is asserted rather than papered
                    // over: an empty path here would be normalized against the
                    // process working directory by `ensure_vault_path`, so the server
                    // would silently index and serve its own CWD. See
                    // [`ResolvedServiceConfig::vault_path`].
                    vault_path: self
                        .vault_path
                        .clone()
                        .expect("a config with no mount table to carry a root vault path"),
                    index_dir: None,
                },
                // Empty by construction, not by omission: this mount is SYNTHESIZED
                // for a legacy `vaultPath` config that has no `mounts` array, so
                // there was never a mount entry for an unknown key to sit on. A
                // legacy config's top-level unknowns are retained on
                // `PersistedServiceConfig` instead.
                unknown: UnknownFields::new(),
            }];
        }
        self.mounts.clone()
    }

    /// True when more than one mount is in play. The gate for every
    /// "not federated yet" guard: single-mount configs must never take one.
    pub fn is_multi_mount(&self) -> bool {
        self.mounts.len() > 1
    }

    /// The ROOT mount. Infallible for the same reason [`Self::mount_table`] is.
    pub fn root_mount(&self) -> MountConfig {
        let table = self.mount_table();
        table
            .into_iter()
            .find(|mount| mount.mount_at.is_empty())
            .expect("a resolved config to declare a root mount")
    }

    /// Where the vault ROOT lives, as one secret-free string.
    ///
    /// What the health / readiness / vault-overview `vaultPath` field reports and what
    /// `doctor` prints on its `vault:` line. For a filesystem root this is the vault
    /// directory rendered exactly as it always was — `Path::display()` on the same
    /// path — so every legacy payload and every golden is unchanged. For a remote root
    /// it is `url/database` or `appId/indexName`; see
    /// [`MountBackendConfig::location`] for why that is safe to print.
    pub fn root_location(&self) -> String {
        self.root_mount().backend.location()
    }

    pub fn service_endpoints(&self) -> ServiceEndpoints {
        ServiceEndpoints {
            mcp: format!(
                "http://{}:{}{}",
                self.http.host, self.http.port, self.http.mcp_path
            ),
            health: format!(
                "http://{}:{}{}",
                self.http.host, self.http.port, self.http.health_path
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_serializes_api_key_ref() {
        let config: PersistedServiceConfig = serde_json::from_str(
            r#"{
                "embedding": {
                    "provider": "openai-compatible",
                    "model": "nomic-embed-text",
                    "baseUrl": "http://localhost:11434/v1",
                    "apiKeyRef": {
                        "kind": "encryptedFile",
                        "id": "openai-embedding"
                    }
                }
            }"#,
        )
        .expect("parse config");

        let reference = config
            .embedding
            .as_ref()
            .and_then(|embedding| embedding.api_key_ref.as_ref())
            .expect("api key ref");
        assert!(matches!(
            reference,
            SecretRef::EncryptedFile { id } if id == "openai-embedding"
        ));

        let serialized = serde_json::to_string(&config).expect("serialize config");
        assert!(serialized.contains("apiKeyRef"));
        assert!(serialized.contains("encryptedFile"));
        assert!(!serialized.contains("apiKey\""));
        assert!(!serialized.contains("apiKeyEnv"));
    }

    #[test]
    fn rejects_old_plaintext_secret_fields() {
        let error = serde_json::from_str::<PersistedServiceConfig>(
            r#"{
                "embedding": {
                    "provider": "openai-compatible",
                    "model": "text-embedding-3-small",
                    "apiKey": "secret"
                }
            }"#,
        )
        .expect_err("old apiKey should be rejected");

        assert!(error.to_string().contains("apiKey"));
    }
}
