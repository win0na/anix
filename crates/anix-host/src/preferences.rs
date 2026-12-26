//! Account defaults, config repository namespaces, and repository switching.
//!
//! [`AccountDefaults`] seeds a new host entry and the local preferences that
//! accompany it. It is a snapshot applied at creation time: it never rewrites
//! an entry that already exists.
//!
//! Every config repository owns an isolated [`RepositoryNamespace`], keyed by
//! its stable [`RepositoryId`]. The namespace holds the checkout, the local
//! override file, per-host guest rootfs, home, and store, plus runtime state,
//! logs, and build caches, so two repositories never share a path.
//!
//! [`switch_repo`] plans a switch between repositories. The plan requires
//! stopping guests, resolving a dirty checkout (commit, stash, discard, or
//! cancel), validating the target, and then replacing the [`ActivePointer`] in
//! one atomic update. A switch never modifies the previous namespace.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::inventory::{check_host_name, valid_secret_path, Class, Host, Inventory};

/// The only account-defaults schema version this crate reads.
pub const PREFERENCES_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Account defaults
// ---------------------------------------------------------------------------

/// The defaults copied into a newly created host entry.
///
/// Defaults are local app settings. They seed the creation form and files but
/// never add fields the inventory schema lacks: modules and secret references
/// go into the [`Host`], while packages, integrations, and login names go into
/// [`HostPreferences`] in the gitignored local preferences. Secret material is
/// never part of defaults; [`AccountDefaults::secrets`] holds tracked secret
/// references such as `secrets/aphone.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountDefaults {
    /// The schema version; only [`PREFERENCES_VERSION`] is read.
    pub version: u32,
    /// The login name for NixOS, WSL, and iOS guest hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux_login: Option<String>,
    /// The login name for nix-darwin hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_login: Option<String>,
    /// The projects directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects_dir: Option<String>,
    /// The IANA time zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// Default inventory modules.
    #[serde(default)]
    pub modules: Vec<String>,
    /// Default extra packages.
    #[serde(default)]
    pub packages: Vec<String>,
    /// Default integrations.
    #[serde(default)]
    pub integrations: Integrations,
    /// Default git and authentication preferences.
    #[serde(default)]
    pub git: GitPreferences,
    /// Default secret references, each `secrets/<name>.yaml`.
    #[serde(default)]
    pub secrets: Vec<String>,
}

impl Default for AccountDefaults {
    fn default() -> Self {
        AccountDefaults {
            version: PREFERENCES_VERSION,
            linux_login: None,
            mac_login: None,
            projects_dir: None,
            time_zone: None,
            modules: Vec::new(),
            packages: Vec::new(),
            integrations: Integrations::default(),
            git: GitPreferences::default(),
            secrets: Vec::new(),
        }
    }
}

impl AccountDefaults {
    /// Validate the schema version, the lists, and the integration settings.
    ///
    /// Reports every problem instead of stopping at the first one.
    pub fn validate(&self) -> Result<(), Vec<PreferencesError>> {
        let mut errors = Vec::new();
        if self.version != PREFERENCES_VERSION {
            errors.push(PreferencesError::Version {
                found: self.version,
            });
        }
        for (field, value) in [
            ("linux_login", self.linux_login.as_deref()),
            ("mac_login", self.mac_login.as_deref()),
            ("projects_dir", self.projects_dir.as_deref()),
            ("time_zone", self.time_zone.as_deref()),
        ] {
            if value.is_some_and(|value| value.trim().is_empty()) {
                errors.push(PreferencesError::EmptySetting { field });
            }
        }
        duplicate_names("modules", &self.modules, &mut errors);
        duplicate_names("packages", &self.packages, &mut errors);
        duplicate_names("secrets", &self.secrets, &mut errors);
        for secret in &self.secrets {
            if !valid_secret_path(secret) {
                errors.push(PreferencesError::InvalidSecret {
                    secret: secret.clone(),
                });
            }
        }
        if let Some(email) = &self.git.user_email {
            if !valid_email(email) {
                errors.push(PreferencesError::InvalidEmail {
                    email: email.clone(),
                });
            }
        }
        self.integrations.validate(&mut errors);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Create a new host entry in `inventory` and return the local
    /// preferences that accompany it.
    ///
    /// Fails with [`PreferencesError::HostExists`] when the inventory already
    /// has an entry named `name`. Defaults never rewrite an existing host, so
    /// nothing changes in that case.
    pub fn apply_to_new_host(
        &self,
        inventory: &mut Inventory,
        name: &str,
        class: Class,
        system: Option<String>,
    ) -> Result<HostPreferences, PreferencesError> {
        if inventory.host(name).is_some() {
            return Err(PreferencesError::HostExists {
                name: name.to_string(),
            });
        }
        check_host_name(name).map_err(|error| PreferencesError::InvalidHostName {
            name: name.to_string(),
            reason: error.to_string(),
        })?;
        inventory.hosts.push(Host {
            name: name.to_string(),
            class,
            system,
            roles: Vec::new(),
            tags: Vec::new(),
            modules: self.modules.clone(),
            secrets: self.secrets.clone(),
            deploy: None,
        });
        Ok(HostPreferences {
            login: self.login_for(class).map(str::to_string),
            projects_dir: self.projects_dir.clone(),
            time_zone: self.time_zone.clone(),
            packages: self.packages.clone(),
            integrations: self.integrations.clone(),
        })
    }

    /// The login name a class uses.
    fn login_for(&self, class: Class) -> Option<&str> {
        match class {
            Class::Darwin => self.mac_login.as_deref(),
            Class::Nixos | Class::NixosWsl | Class::Ios => self.linux_login.as_deref(),
            Class::Windows => None,
        }
    }
}

/// The per-host local preferences that do not fit the inventory schema.
///
/// They live in the gitignored `local/preferences.toml` under `hosts.<name>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostPreferences {
    /// The login name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// The projects directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects_dir: Option<String>,
    /// The IANA time zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// Extra packages for the host.
    #[serde(default)]
    pub packages: Vec<String>,
    /// Integration options for the host.
    #[serde(default)]
    pub integrations: Integrations,
}

/// The optional host integrations a default may turn on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Integrations {
    /// Join the host to Tailscale.
    #[serde(default)]
    pub tailscale: bool,
    /// Run the Rex app server on the host.
    #[serde(default)]
    pub rex: bool,
    /// Use a Nix binary cache.
    #[serde(default)]
    pub cache: CacheIntegration,
    /// Offload builds to another host.
    #[serde(default)]
    pub remote_builder: RemoteBuilderIntegration,
}

impl Integrations {
    fn validate(&self, errors: &mut Vec<PreferencesError>) {
        self.cache.validate(errors);
        self.remote_builder.validate(errors);
    }
}

/// The Nix binary cache integration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheIntegration {
    /// Whether the cache is used.
    #[serde(default)]
    pub enabled: bool,
    /// The substituter URL; required when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub substituter: Option<String>,
}

impl CacheIntegration {
    fn validate(&self, errors: &mut Vec<PreferencesError>) {
        if !self.enabled {
            return;
        }
        match self.substituter.as_deref() {
            None => errors.push(PreferencesError::CacheWithoutSubstituter),
            Some(url) if !url.starts_with("https://") && !url.starts_with("http://") => {
                errors.push(PreferencesError::InvalidSubstituter {
                    url: url.to_string(),
                });
            }
            Some(_) => {}
        }
    }
}

/// The remote builder integration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteBuilderIntegration {
    /// Whether builds are offloaded.
    #[serde(default)]
    pub enabled: bool,
    /// The inventory host name of the builder; required when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl RemoteBuilderIntegration {
    fn validate(&self, errors: &mut Vec<PreferencesError>) {
        if !self.enabled {
            return;
        }
        match self.host.as_deref() {
            None => errors.push(PreferencesError::RemoteBuilderWithoutHost),
            Some(host) => {
                if let Err(error) = check_host_name(host) {
                    errors.push(PreferencesError::InvalidRemoteBuilderHost {
                        host: host.to_string(),
                        reason: error.to_string(),
                    });
                }
            }
        }
    }
}

/// Git and authentication preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitPreferences {
    /// The commit author name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_name: Option<String>,
    /// The commit author email.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_email: Option<String>,
    /// The default branch name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// Whether commits are signed by default.
    #[serde(default)]
    pub sign_commits: bool,
}

/// One account-defaults validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreferencesError {
    Version { found: u32 },
    DuplicateName { field: &'static str, name: String },
    InvalidSecret { secret: String },
    InvalidEmail { email: String },
    EmptySetting { field: &'static str },
    CacheWithoutSubstituter,
    InvalidSubstituter { url: String },
    RemoteBuilderWithoutHost,
    InvalidRemoteBuilderHost { host: String, reason: String },
    HostExists { name: String },
    InvalidHostName { name: String, reason: String },
}

impl fmt::Display for PreferencesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PreferencesError::Version { found } => write!(
                f,
                "unsupported preferences version {found}; this build reads version {PREFERENCES_VERSION}"
            ),
            PreferencesError::DuplicateName { field, name } => {
                write!(f, "duplicate {field} name {name}")
            }
            PreferencesError::InvalidSecret { secret } => write!(
                f,
                "invalid secret reference {secret}: expected secrets/<name>.yaml"
            ),
            PreferencesError::InvalidEmail { email } => {
                write!(f, "invalid git email {email}")
            }
            PreferencesError::EmptySetting { field } => {
                write!(f, "the setting {field} is empty")
            }
            PreferencesError::CacheWithoutSubstituter => {
                write!(f, "the cache integration is enabled without a substituter")
            }
            PreferencesError::InvalidSubstituter { url } => write!(
                f,
                "invalid substituter {url}: expected an http:// or https:// URL"
            ),
            PreferencesError::RemoteBuilderWithoutHost => {
                write!(f, "the remote builder integration is enabled without a host")
            }
            PreferencesError::InvalidRemoteBuilderHost { host, reason } => {
                write!(f, "invalid remote builder host {host}: {reason}")
            }
            PreferencesError::HostExists { name } => {
                write!(f, "host {name} already exists; defaults only apply to new hosts")
            }
            PreferencesError::InvalidHostName { name, reason } => {
                write!(f, "invalid host name {name}: {reason}")
            }
        }
    }
}

impl std::error::Error for PreferencesError {}

/// Add one duplicate error per repeated name.
fn duplicate_names(field: &'static str, names: &[String], errors: &mut Vec<PreferencesError>) {
    let mut seen = BTreeSet::new();
    for name in names {
        if !seen.insert(name.as_str()) {
            errors.push(PreferencesError::DuplicateName {
                field,
                name: name.clone(),
            });
        }
    }
}

/// A minimal email shape: `local@domain.tld` without whitespace.
fn valid_email(email: &str) -> bool {
    match email.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !email.chars().any(char::is_whitespace)
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Config repository namespaces
// ---------------------------------------------------------------------------

/// The longest repository ID, in bytes.
pub const MAX_REPOSITORY_ID_LEN: usize = 64;

/// A stable config repository identity.
///
/// The ID is one lowercase path component. It names the repository's
/// namespace directory, so it stays stable across clones, checkouts, and
/// display-name changes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RepositoryId(String);

impl RepositoryId {
    /// Validate `text` as a repository ID.
    ///
    /// It must be 1 to 64 characters matching
    /// `^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$`.
    pub fn parse(text: impl Into<String>) -> Result<Self, NamespaceError> {
        let text = text.into();
        let bytes = text.as_bytes();
        let edge = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        let valid = !bytes.is_empty()
            && bytes.len() <= MAX_REPOSITORY_ID_LEN
            && edge(bytes[0])
            && edge(bytes[bytes.len() - 1])
            && bytes.iter().all(|byte| edge(*byte) || *byte == b'-');
        if valid {
            Ok(RepositoryId(text))
        } else {
            Err(NamespaceError::InvalidRepositoryId {
                id: text,
                reason: format!(
                    "it must match ^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$ and be at most {MAX_REPOSITORY_ID_LEN} characters"
                ),
            })
        }
    }

    /// The ID as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RepositoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One config repository: a stable identity plus user-facing metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigRepository {
    id: RepositoryId,
    display_name: String,
    remote: Option<String>,
}

impl ConfigRepository {
    /// A repository with `id` and a display name.
    pub fn new(id: RepositoryId, display_name: impl Into<String>) -> Self {
        ConfigRepository {
            id,
            display_name: display_name.into(),
            remote: None,
        }
    }

    /// Attach the git remote.
    pub fn with_remote(mut self, remote: impl Into<String>) -> Self {
        self.remote = Some(remote.into());
        self
    }

    /// The stable identity.
    pub fn id(&self) -> &RepositoryId {
        &self.id
    }

    /// The user-facing name.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// The git remote, if any.
    pub fn remote(&self) -> Option<&str> {
        self.remote.as_deref()
    }

    /// The isolated namespace for this repository under `base`.
    pub fn namespace(&self, base: &Path) -> RepositoryNamespace {
        let root = base.join("repositories").join(self.id.as_str());
        RepositoryNamespace {
            checkout: root.join("checkout"),
            local_overrides: root.join("local").join("preferences.toml"),
            runtime: root.join("run"),
            logs: root.join("logs"),
            build_cache: root.join("cache"),
            guests: BTreeMap::new(),
            root,
        }
    }
}

/// Every path one config repository owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryNamespace {
    /// The namespace root; every other path is below it.
    pub root: PathBuf,
    /// The config repository checkout.
    pub checkout: PathBuf,
    /// The local override file, kept out of the checkout so discarding
    /// checkout changes never touches it.
    pub local_overrides: PathBuf,
    /// Runtime state, such as sockets and pid files.
    pub runtime: PathBuf,
    /// Logs.
    pub logs: PathBuf,
    /// Build caches.
    pub build_cache: PathBuf,
    /// Guest directories by host name.
    pub guests: BTreeMap<String, GuestNamespace>,
}

/// Per-host guest paths inside a repository namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestNamespace {
    /// The host name.
    pub host: String,
    /// The guest directory; `rootfs`, `home`, and `store` are below it.
    pub root: PathBuf,
    /// The guest root filesystem.
    pub rootfs: PathBuf,
    /// The guest home directory.
    pub home: PathBuf,
    /// The guest Nix store.
    pub store: PathBuf,
}

impl GuestNamespace {
    fn new(root: &Path, host: &str) -> Result<Self, NamespaceError> {
        check_host_name(host).map_err(|error| NamespaceError::InvalidHost {
            host: host.to_string(),
            reason: error.to_string(),
        })?;
        let base = root.join("guests").join(host);
        Ok(GuestNamespace {
            host: host.to_string(),
            rootfs: base.join("rootfs"),
            home: base.join("home"),
            store: base.join("store"),
            root: base,
        })
    }

    fn validate(&self, errors: &mut Vec<NamespaceError>) {
        let paths = [&self.rootfs, &self.home, &self.store];
        for path in paths {
            if path == &self.root || !path.starts_with(&self.root) {
                errors.push(NamespaceError::NotUnderRoot {
                    path: path.clone(),
                    root: self.root.clone(),
                });
            }
        }
        for (index, first) in paths.iter().enumerate() {
            for second in &paths[index + 1..] {
                let first = first.as_path();
                let second = second.as_path();
                if first == second || first.starts_with(second) || second.starts_with(first) {
                    errors.push(NamespaceError::Overlap {
                        first: first.to_path_buf(),
                        second: second.to_path_buf(),
                    });
                }
            }
        }
    }
}

impl RepositoryNamespace {
    /// Add the guest paths for `host`.
    pub fn with_guest(mut self, host: &str) -> Result<Self, NamespaceError> {
        let guest = GuestNamespace::new(&self.root, host)?;
        self.guests.insert(host.to_string(), guest);
        Ok(self)
    }

    /// The guest paths for `host`, if added.
    pub fn guest(&self, host: &str) -> Option<&GuestNamespace> {
        self.guests.get(host)
    }

    /// Every top-level path this namespace owns, including each guest root.
    pub fn owned_paths(&self) -> Vec<&Path> {
        let mut paths = vec![
            self.checkout.as_path(),
            self.local_overrides.as_path(),
            self.runtime.as_path(),
            self.logs.as_path(),
            self.build_cache.as_path(),
        ];
        for guest in self.guests.values() {
            paths.push(guest.root.as_path());
        }
        paths
    }

    /// Check that every owned path stays under the root and that no two
    /// owned paths overlap.
    pub fn validate(&self) -> Result<(), Vec<NamespaceError>> {
        let mut errors = Vec::new();
        let mut owned: Vec<&Path> = Vec::new();
        for path in self.owned_paths() {
            if path == self.root || !path.starts_with(&self.root) {
                errors.push(NamespaceError::NotUnderRoot {
                    path: path.to_path_buf(),
                    root: self.root.clone(),
                });
            } else {
                owned.push(path);
            }
        }
        for (index, first) in owned.iter().enumerate() {
            for second in &owned[index + 1..] {
                if first == second || first.starts_with(*second) || second.starts_with(*first) {
                    errors.push(NamespaceError::Overlap {
                        first: first.to_path_buf(),
                        second: second.to_path_buf(),
                    });
                }
            }
        }
        for guest in self.guests.values() {
            guest.validate(&mut errors);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Check that no two repository namespaces share a path.
pub fn validate_isolation(namespaces: &[RepositoryNamespace]) -> Result<(), Vec<NamespaceError>> {
    let mut errors = Vec::new();
    for (index, first) in namespaces.iter().enumerate() {
        for second in &namespaces[index + 1..] {
            if first.root == second.root
                || first.root.starts_with(&second.root)
                || second.root.starts_with(&first.root)
            {
                errors.push(NamespaceError::Overlap {
                    first: first.root.clone(),
                    second: second.root.clone(),
                });
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// One repository identity or namespace error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamespaceError {
    InvalidRepositoryId { id: String, reason: String },
    InvalidHost { host: String, reason: String },
    NotUnderRoot { path: PathBuf, root: PathBuf },
    Overlap { first: PathBuf, second: PathBuf },
}

impl fmt::Display for NamespaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NamespaceError::InvalidRepositoryId { id, reason } => {
                write!(f, "invalid repository ID {id:?}: {reason}")
            }
            NamespaceError::InvalidHost { host, reason } => {
                write!(f, "invalid guest host {host}: {reason}")
            }
            NamespaceError::NotUnderRoot { path, root } => {
                write!(f, "{} is not under {}", path.display(), root.display())
            }
            NamespaceError::Overlap { first, second } => write!(
                f,
                "the paths {} and {} overlap",
                first.display(),
                second.display()
            ),
        }
    }
}

impl std::error::Error for NamespaceError {}

// ---------------------------------------------------------------------------
// Switching the active repository
// ---------------------------------------------------------------------------

/// How to resolve a checkout with uncommitted changes before switching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirtyChoice {
    /// Commit the changes.
    Commit,
    /// Stash the changes.
    Stash,
    /// Discard the changes.
    Discard,
    /// Abort the switch.
    Cancel,
}

impl DirtyChoice {
    /// Every choice, in display order.
    pub const ALL: [DirtyChoice; 4] = [
        DirtyChoice::Commit,
        DirtyChoice::Stash,
        DirtyChoice::Discard,
        DirtyChoice::Cancel,
    ];
}

impl fmt::Display for DirtyChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DirtyChoice::Commit => "commit",
            DirtyChoice::Stash => "stash",
            DirtyChoice::Discard => "discard",
            DirtyChoice::Cancel => "cancel",
        })
    }
}

/// One step of a repository switch, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchStep {
    /// Stop the running guest processes and checkpoint their state.
    StopGuests,
    /// Commit, stash, or discard the current checkout, or cancel.
    ResolveDirtyRepo,
    /// Validate the target repository.
    ValidateTarget,
    /// Replace the active pointer in one atomic update.
    UpdateActivePointer,
}

/// A planned switch from the current repository to a target.
///
/// [`switch_repo`] builds it. The caller stops guests, resolves a dirty
/// checkout, and then [`commit`](SwitchPlan::commit)s the pointer update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchPlan {
    current: Option<ConfigRepository>,
    target: ConfigRepository,
    guests_running: bool,
    dirty: bool,
    dirty_resolution: Option<DirtyChoice>,
}

impl SwitchPlan {
    /// The repository that is active now, if any.
    pub fn current(&self) -> Option<&ConfigRepository> {
        self.current.as_ref()
    }

    /// The repository to switch to.
    pub fn target(&self) -> &ConfigRepository {
        &self.target
    }

    /// The steps that remain, in order.
    pub fn steps(&self) -> Vec<SwitchStep> {
        let mut steps = Vec::new();
        if self.guests_running {
            steps.push(SwitchStep::StopGuests);
        }
        if self.dirty {
            steps.push(SwitchStep::ResolveDirtyRepo);
        }
        steps.push(SwitchStep::ValidateTarget);
        steps.push(SwitchStep::UpdateActivePointer);
        steps
    }

    /// Whether running guests must stop before the switch.
    pub fn requires_guest_stop(&self) -> bool {
        self.guests_running
    }

    /// Whether the checkout has uncommitted changes to resolve.
    pub fn requires_dirty_resolution(&self) -> bool {
        self.dirty
    }

    /// The choices offered for a dirty checkout.
    pub fn dirty_choices(&self) -> &'static [DirtyChoice] {
        &DirtyChoice::ALL
    }

    /// The resolution chosen for a dirty checkout, if any.
    pub fn dirty_resolution(&self) -> Option<DirtyChoice> {
        self.dirty_resolution
    }

    /// Record that the guests stopped. Idempotent.
    pub fn guests_stopped(&mut self) {
        self.guests_running = false;
    }

    /// Resolve the dirty checkout.
    ///
    /// [`DirtyChoice::Cancel`] aborts the switch with
    /// [`SwitchError::Cancelled`] and leaves the plan unchanged.
    pub fn resolve_dirty(&mut self, choice: DirtyChoice) -> Result<(), SwitchError> {
        if !self.dirty {
            return Ok(());
        }
        if choice == DirtyChoice::Cancel {
            return Err(SwitchError::Cancelled);
        }
        self.dirty = false;
        self.dirty_resolution = Some(choice);
        Ok(())
    }

    /// Atomically replace the active pointer.
    ///
    /// Fails while guests run or a dirty checkout is unresolved, and when the
    /// pointer changed since the plan was made.
    pub fn commit(&self, pointer: &mut ActivePointer) -> Result<SwitchOutcome, SwitchError> {
        if self.guests_running {
            return Err(SwitchError::GuestsRunning);
        }
        if self.dirty {
            return Err(SwitchError::DirtyRepoUnresolved);
        }
        let expected = self.current.as_ref().map(|repo| repo.id.clone());
        let previous = pointer.compare_and_swap(expected.as_ref(), self.target.id.clone())?;
        Ok(SwitchOutcome {
            previous,
            active: self.target.id.clone(),
        })
    }
}

/// The single active config repository pointer.
///
/// A switch replaces the whole value in one update, so readers see either the
/// old repository or the new one, never a mix. [`compare_and_swap`] refuses a
/// plan made against a stale value.
///
/// [`compare_and_swap`]: ActivePointer::compare_and_swap
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivePointer {
    active: Option<RepositoryId>,
}

impl ActivePointer {
    /// A pointer that starts at `active`.
    pub fn new(active: Option<RepositoryId>) -> Self {
        ActivePointer { active }
    }

    /// The active repository ID, if any.
    pub fn active(&self) -> Option<&RepositoryId> {
        self.active.as_ref()
    }

    /// Replace the pointer, returning the previous value.
    pub fn switch_to(&mut self, target: RepositoryId) -> Option<RepositoryId> {
        self.active.replace(target)
    }

    /// Replace the pointer only when it still holds `expected`.
    pub fn compare_and_swap(
        &mut self,
        expected: Option<&RepositoryId>,
        target: RepositoryId,
    ) -> Result<Option<RepositoryId>, SwitchError> {
        if self.active.as_ref() != expected {
            return Err(SwitchError::StalePointer {
                expected: expected.map(ToString::to_string),
                actual: self.active.as_ref().map(ToString::to_string),
            });
        }
        Ok(self.active.replace(target))
    }
}

/// The result of a committed switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOutcome {
    /// The repository that was active before.
    pub previous: Option<RepositoryId>,
    /// The repository that is active now.
    pub active: RepositoryId,
}

/// One repository switch error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchError {
    AlreadyActive { id: String },
    InvalidTarget { reason: String },
    GuestsRunning,
    DirtyRepoUnresolved,
    Cancelled,
    StalePointer {
        expected: Option<String>,
        actual: Option<String>,
    },
}

impl fmt::Display for SwitchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SwitchError::AlreadyActive { id } => {
                write!(f, "repository {id} is already active")
            }
            SwitchError::InvalidTarget { reason } => {
                write!(f, "invalid switch target: {reason}")
            }
            SwitchError::GuestsRunning => {
                write!(f, "guests are running; stop them before switching")
            }
            SwitchError::DirtyRepoUnresolved => {
                write!(f, "the checkout has uncommitted changes; commit, stash, or discard them, or cancel")
            }
            SwitchError::Cancelled => write!(f, "the switch was cancelled"),
            SwitchError::StalePointer { expected, actual } => write!(
                f,
                "the active repository changed: expected {}, found {}",
                expected.as_deref().unwrap_or("none"),
                actual.as_deref().unwrap_or("none")
            ),
        }
    }
}

impl std::error::Error for SwitchError {}

/// Plan a switch to `target`.
///
/// `current` is the active repository, `git_dirty` says the current checkout
/// has uncommitted changes, and `guests_running` says guest processes are
/// alive. Nothing changes until [`SwitchPlan::commit`].
pub fn switch_repo(
    current: Option<&ConfigRepository>,
    target: &ConfigRepository,
    git_dirty: bool,
    guests_running: bool,
) -> Result<SwitchPlan, SwitchError> {
    if let Some(current) = current {
        if current.id == target.id {
            return Err(SwitchError::AlreadyActive {
                id: target.id.to_string(),
            });
        }
    }
    if target.display_name.trim().is_empty() {
        return Err(SwitchError::InvalidTarget {
            reason: "the display name is empty".to_string(),
        });
    }
    Ok(SwitchPlan {
        // Without a current checkout there is nothing to be dirty.
        dirty: git_dirty && current.is_some(),
        current: current.cloned(),
        target: target.clone(),
        guests_running,
        dirty_resolution: None,
    })
}

#[cfg(test)]
mod tests;
