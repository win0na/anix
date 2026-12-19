//! Deterministic entitlement and distribution capability model.
//!
//! The app does not assume a feature works because it was signed by a
//! particular team or installed a particular way. Each run combines the
//! facts from the supplied [`ProvisioningProfile`] with a [`RuntimeProbe`] and
//! asks [`probe`] for a [`CapabilityReport`]. The computation is pure: it has
//! no platform calls and no hidden global state, so callers can supply the
//! parsed profile facts and runtime observations directly.
//!
//! Features either stay [`CapabilityStatus::Available`], fall back to a
//! documented lower-level behavior ([`CapabilityStatus::Degraded`]), or are
//! disabled with a [`CapabilityReason`] ([`CapabilityStatus::Unavailable`]).
//! Distribution alone never turns on a feature whose entitlement is absent.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// How the app was signed and installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Distribution {
    /// CI simulator build, ad-hoc signed, with no device services.
    Simulator,
    /// Ad-hoc or re-signed sideload.
    AdHoc,
    /// Free Apple developer profile re-signed through a sideload installer.
    FreeSideload,
    /// Paid Apple developer team profile.
    PaidDeveloper,
    /// Enterprise distribution profile.
    Enterprise,
    /// App Store distribution.
    AppStore,
}

/// A capability key declared by the provisioning profile or app declaration.
///
/// The canonical strings returned by [`Entitlement::key`] are the model keys
/// accepted by [`Entitlement::from_key`]. A caller that parses a platform
/// provisioning profile maps its raw keys onto these values before building a
/// [`ProvisioningProfile`]. Unknown non-empty keys are preserved as
/// [`Entitlement::Custom`] and never satisfy a different requirement.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Entitlement {
    /// Keychain access groups, used by keychain-backed secrets.
    KeychainAccessGroups,
    /// Shared app group containers.
    AppGroups,
    /// iCloud container access for backup data.
    ICloud,
    /// CloudKit container access for backup data.
    CloudKit,
    /// Associated domains for universal-link actions.
    AssociatedDomains,
    /// App Intents and Shortcuts actions.
    AppIntents,
    /// Home-screen and lock-screen widgets.
    Widgets,
    /// Live Activities for bootstrap and builds.
    LiveActivities,
    /// Push notification environment entitlement.
    PushNotifications,
    /// Continued background processing task entitlement.
    BackgroundContinuedProcessing,
    /// FileProvider extension capability.
    FileProvider,
    /// JIT code execution entitlement.
    Jit,
    /// Multiple-scene lifecycle entitlement.
    MultipleScenes,
    /// External display scene entitlement.
    ExternalDisplay,
    /// An unmodelled non-empty entitlement key.
    Custom(String),
}

impl Entitlement {
    /// Returns the canonical model key for this entitlement.
    pub fn key(&self) -> &str {
        match self {
            Self::KeychainAccessGroups => "keychain-access-groups",
            Self::AppGroups => "com.apple.security.application-groups",
            Self::ICloud => "com.apple.developer.icloud-container-identifiers",
            Self::CloudKit => "com.apple.developer.icloud-services",
            Self::AssociatedDomains => "com.apple.developer.associated-domains",
            Self::AppIntents => "com.apple.developer.app-intents",
            Self::Widgets => "com.apple.developer.widgets",
            Self::LiveActivities => "com.apple.developer.live-activities",
            Self::PushNotifications => "aps-environment",
            Self::BackgroundContinuedProcessing => {
                "com.apple.developer.background-tasks.continued-processing"
            }
            Self::FileProvider => "com.apple.developer.file-provider",
            Self::Jit => "com.apple.developer.jit",
            Self::MultipleScenes => "com.apple.developer.multiple-scenes",
            Self::ExternalDisplay => "com.apple.developer.external-display",
            Self::Custom(key) => key,
        }
    }

    /// Parses one model entitlement key.
    ///
    /// Surrounding whitespace is ignored. An empty key, a key containing
    /// whitespace, or a control character is rejected. An otherwise valid key
    /// that is not modelled becomes [`Entitlement::Custom`].
    pub fn from_key(raw: &str) -> Result<Self, EntitlementKeyError> {
        let key = raw.trim();
        if key.is_empty()
            || key
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(EntitlementKeyError {
                key: raw.to_owned(),
            });
        }

        let entitlement = match key {
            "keychain-access-groups" => Self::KeychainAccessGroups,
            "com.apple.security.application-groups" | "app-groups" => Self::AppGroups,
            "com.apple.developer.icloud-container-identifiers" | "icloud" => Self::ICloud,
            "com.apple.developer.icloud-services" | "cloudkit" => Self::CloudKit,
            "com.apple.developer.associated-domains" | "associated-domains" => {
                Self::AssociatedDomains
            }
            "com.apple.developer.app-intents" | "app-intents" => Self::AppIntents,
            "com.apple.developer.widgets" | "widgets" => Self::Widgets,
            "com.apple.developer.live-activities" | "live-activities" => Self::LiveActivities,
            "aps-environment" | "push-notifications" => Self::PushNotifications,
            "com.apple.developer.background-tasks.continued-processing"
            | "background-continued-processing" => Self::BackgroundContinuedProcessing,
            "com.apple.developer.file-provider" | "file-provider" => Self::FileProvider,
            "com.apple.developer.jit" | "com.apple.security.cs.allow-jit" | "jit" => Self::Jit,
            "com.apple.developer.multiple-scenes" | "multiple-scenes" => Self::MultipleScenes,
            "com.apple.developer.external-display" | "external-display" => Self::ExternalDisplay,
            other => Self::Custom(other.to_owned()),
        };
        Ok(entitlement)
    }
}

impl fmt::Display for Entitlement {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.key())
    }
}

/// Error returned when an entitlement key is empty or malformed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntitlementKeyError {
    key: String,
}

impl EntitlementKeyError {
    /// The rejected raw key.
    pub fn key(&self) -> &str {
        &self.key
    }
}

impl fmt::Display for EntitlementKeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid entitlement key: {:?}", self.key)
    }
}

impl std::error::Error for EntitlementKeyError {}

/// A user-facing capability surfaced by the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Feature {
    /// Biometric-protected secrets in Keychain.
    BiometricSecrets,
    /// Local network access for host connections.
    LocalNetwork,
    /// Native host hub and management UI.
    HostHub,
    /// User notifications for builds and events.
    Notifications,
    /// Background keepalive for long-running guest work.
    BackgroundKeepAlive,
    /// iCloud backup of config and selected guest home files.
    ICloudBackup,
    /// Files-style browser and system Files integration.
    FilesBrowser,
    /// App Intents and Shortcuts actions.
    AppIntents,
    /// Widgets for status and builds.
    Widgets,
    /// Live Activities for bootstrap and builds.
    LiveActivities,
    /// JIT execution for guests.
    Jit,
    /// Multiple guest window scenes.
    MultipleScenes,
    /// External display scene extension.
    ExternalDisplay,
    /// Hardware graphics acceleration; software rendering is the fallback.
    GpuAcceleration,
    /// URL actions and QR recovery flows.
    UrlQrRecovery,
}

impl Feature {
    /// Every feature in deterministic probe and display order.
    pub const ALL: [Feature; 15] = [
        Feature::BiometricSecrets,
        Feature::LocalNetwork,
        Feature::HostHub,
        Feature::Notifications,
        Feature::BackgroundKeepAlive,
        Feature::ICloudBackup,
        Feature::FilesBrowser,
        Feature::AppIntents,
        Feature::Widgets,
        Feature::LiveActivities,
        Feature::Jit,
        Feature::MultipleScenes,
        Feature::ExternalDisplay,
        Feature::GpuAcceleration,
        Feature::UrlQrRecovery,
    ];
}

/// User permission state for a feature that prompts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionState {
    /// The user granted the permission.
    Granted,
    /// The user denied the permission.
    Denied,
    /// The app has not asked yet.
    NotDetermined,
    /// The feature does not require this permission.
    NotRequired,
}

/// A permission that a feature may request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Permission {
    /// User notifications.
    Notifications,
    /// Local network access.
    LocalNetwork,
    /// Face ID or Touch ID confirmation.
    Biometrics,
}

/// Coarse memory tier reported by the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryTier {
    /// Lower-memory device using automatic limits and the compact shell.
    Constrained,
    /// Standard device memory.
    Standard,
    /// High-memory device.
    High,
}

impl Default for MemoryTier {
    fn default() -> Self {
        Self::Constrained
    }
}

/// Hardware facts reported at runtime.
///
/// The defaults are deliberately conservative: no JIT, no GPU acceleration,
/// no external display, and constrained memory. Callers must explicitly
/// report stronger hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareLimits {
    /// Whether the CPU and OS allow JIT execution.
    pub jit_capable: bool,
    /// Whether hardware GPU acceleration is available.
    pub gpu_acceleration: bool,
    /// Whether an external display scene can be presented.
    pub external_display_supported: bool,
    /// Device memory tier.
    pub memory_tier: MemoryTier,
}

impl Default for HardwareLimits {
    fn default() -> Self {
        Self {
            jit_capable: false,
            gpu_acceleration: false,
            external_display_supported: false,
            memory_tier: MemoryTier::Constrained,
        }
    }
}

/// Explicit profile facts supplied by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvisioningProfile {
    distribution: Distribution,
    entitlements: BTreeSet<Entitlement>,
}

impl ProvisioningProfile {
    /// Creates a profile with no declared entitlements.
    pub fn new(distribution: Distribution) -> Self {
        Self {
            distribution,
            entitlements: BTreeSet::new(),
        }
    }

    /// Creates a profile from an explicit entitlement set.
    pub fn with_entitlements<I>(distribution: Distribution, entitlements: I) -> Self
    where
        I: IntoIterator<Item = Entitlement>,
    {
        Self {
            distribution,
            entitlements: entitlements.into_iter().collect(),
        }
    }

    /// Creates a profile by parsing entitlement keys.
    ///
    /// Duplicate keys collapse into one entitlement. An invalid key fails the
    /// whole parse.
    pub fn from_entitlement_keys<I, S>(
        distribution: Distribution,
        keys: I,
    ) -> Result<Self, EntitlementKeyError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut entitlements = BTreeSet::new();
        for key in keys {
            entitlements.insert(Entitlement::from_key(key.as_ref())?);
        }
        Ok(Self {
            distribution,
            entitlements,
        })
    }

    /// The distribution that installed the app.
    pub fn distribution(&self) -> Distribution {
        self.distribution
    }

    /// The declared entitlement set.
    pub fn entitlements(&self) -> &BTreeSet<Entitlement> {
        &self.entitlements
    }

    /// Whether the profile explicitly declares `entitlement`.
    pub fn has(&self, entitlement: &Entitlement) -> bool {
        self.entitlements.contains(entitlement)
    }
}

/// Runtime observations supplied by the caller.
///
/// Missing permission entries are treated as
/// [`PermissionState::NotDetermined`]. Features missing from `os_support` are
/// treated as supported. The probe never mutates these facts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuntimeProbe {
    /// Permission states keyed by permission.
    pub permissions: BTreeMap<Permission, PermissionState>,
    /// Hardware facts.
    pub hardware: HardwareLimits,
    /// Per-feature OS version support; absent entries are supported.
    pub os_support: BTreeMap<Feature, bool>,
    /// Features whose runtime launch probe failed.
    pub probe_failures: BTreeSet<Feature>,
}

impl RuntimeProbe {
    /// Returns the permission state, defaulting to `NotDetermined`.
    pub fn permission(&self, permission: Permission) -> PermissionState {
        self.permissions
            .get(&permission)
            .copied()
            .unwrap_or(PermissionState::NotDetermined)
    }

    /// Returns whether the OS reports support for the feature.
    pub fn os_supports(&self, feature: Feature) -> bool {
        self.os_support.get(&feature).copied().unwrap_or(true)
    }

    /// Returns whether the feature's runtime probe failed.
    pub fn probe_failed(&self, feature: Feature) -> bool {
        self.probe_failures.contains(&feature)
    }
}

/// A lower-level behavior used when a feature cannot use its preferred path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fallback {
    /// Run guests in the interpreter instead of JIT.
    Interpreter,
    /// Keep backups on local storage instead of iCloud.
    LocalBackup,
    /// Use the local Files browser instead of system Files integration.
    LocalFilesBrowser,
    /// Pause work on suspension instead of continued background execution.
    PausedOnSuspend,
    /// Use the single-scene in-app window manager.
    SingleScene,
    /// Render with llvmpipe/software GPU paths.
    SoftwareGpu,
    /// Keep secrets in memory instead of Keychain biometric access.
    InMemorySecrets,
    /// Keep in-app QR recovery while URL actions are disabled.
    QrRecoveryOnly,
}

/// Why a capability is unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CapabilityReason {
    /// The provisioning profile does not declare a required entitlement.
    MissingEntitlement,
    /// The distribution does not support the capability path.
    UnsupportedDistribution,
    /// The user denied a required permission.
    PermissionDenied,
    /// The app has not asked for a required permission yet.
    PermissionNotDetermined,
    /// The hardware does not support the capability.
    HardwareUnsupported,
    /// The OS version does not support the capability.
    OsUnsupported,
    /// The feature's runtime probe failed.
    RuntimeProbeFailed,
}

/// Result of probing one feature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CapabilityStatus {
    /// The feature can use its preferred path.
    Available,
    /// The feature is usable through a documented fallback.
    Degraded {
        /// The fallback behavior.
        fallback: Fallback,
    },
    /// The feature is disabled with a reason.
    Unavailable {
        /// Why the feature is disabled.
        reason: CapabilityReason,
    },
}

impl CapabilityStatus {
    /// Returns true only for [`CapabilityStatus::Available`].
    pub fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }

    /// Returns the fallback when the status is degraded.
    pub fn fallback(self) -> Option<Fallback> {
        match self {
            Self::Degraded { fallback } => Some(fallback),
            _ => None,
        }
    }

    /// Returns the reason when the status is unavailable.
    pub fn unavailable_reason(self) -> Option<CapabilityReason> {
        match self {
            Self::Unavailable { reason } => Some(reason),
            _ => None,
        }
    }
}

/// The capability result for every feature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityReport {
    distribution: Distribution,
    statuses: BTreeMap<Feature, CapabilityStatus>,
}

impl CapabilityReport {
    /// The distribution that produced this report.
    pub fn distribution(&self) -> Distribution {
        self.distribution
    }

    /// Looks up one feature's status.
    pub fn status(&self, feature: Feature) -> CapabilityStatus {
        self.statuses
            .get(&feature)
            .copied()
            .expect("probe covers every feature")
    }

    /// All feature statuses keyed deterministically by feature.
    pub fn statuses(&self) -> &BTreeMap<Feature, CapabilityStatus> {
        &self.statuses
    }
}

/// Probes every feature from the supplied profile and runtime facts.
///
/// The call is deterministic and side-effect free. It never marks a feature
/// available from the distribution alone: declared entitlements, permissions,
/// hardware, OS support, and probe results must all satisfy the requirement.
pub fn probe(profile: &ProvisioningProfile, runtime: &RuntimeProbe) -> CapabilityReport {
    let mut statuses = BTreeMap::new();
    for feature in Feature::ALL {
        statuses.insert(feature, probe_feature(profile, runtime, feature));
    }
    CapabilityReport {
        distribution: profile.distribution,
        statuses,
    }
}

fn probe_feature(
    profile: &ProvisioningProfile,
    runtime: &RuntimeProbe,
    feature: Feature,
) -> CapabilityStatus {
    if let Some(status) = distribution_override(profile.distribution, feature) {
        return status;
    }

    match feature {
        Feature::BiometricSecrets => {
            if !profile.has(&Entitlement::KeychainAccessGroups) {
                return unavailable(CapabilityReason::MissingEntitlement);
            }
            if let Err(reason) = check_permission(runtime, Permission::Biometrics) {
                return unavailable(reason);
            }
            if !runtime.os_supports(feature) {
                return unavailable(CapabilityReason::OsUnsupported);
            }
            if runtime.probe_failed(feature) {
                return unavailable(CapabilityReason::RuntimeProbeFailed);
            }
            CapabilityStatus::Available
        }
        Feature::LocalNetwork => {
            if let Err(reason) = check_permission(runtime, Permission::LocalNetwork) {
                return unavailable(reason);
            }
            finish_strict(runtime, feature)
        }
        Feature::HostHub => finish_strict(runtime, feature),
        Feature::Notifications => {
            if !profile.has(&Entitlement::PushNotifications) {
                return unavailable(CapabilityReason::MissingEntitlement);
            }
            if let Err(reason) = check_permission(runtime, Permission::Notifications) {
                return unavailable(reason);
            }
            finish_strict(runtime, feature)
        }
        Feature::BackgroundKeepAlive => {
            if !profile.has(&Entitlement::BackgroundContinuedProcessing)
                || !runtime.os_supports(feature)
                || runtime.probe_failed(feature)
            {
                return degraded(Fallback::PausedOnSuspend);
            }
            CapabilityStatus::Available
        }
        Feature::ICloudBackup => {
            if !(profile.has(&Entitlement::ICloud) || profile.has(&Entitlement::CloudKit))
                || !runtime.os_supports(feature)
                || runtime.probe_failed(feature)
            {
                return degraded(Fallback::LocalBackup);
            }
            CapabilityStatus::Available
        }
        Feature::FilesBrowser => {
            if !profile.has(&Entitlement::AppGroups)
                || !profile.has(&Entitlement::FileProvider)
                || !runtime.os_supports(feature)
                || runtime.probe_failed(feature)
            {
                return degraded(Fallback::LocalFilesBrowser);
            }
            CapabilityStatus::Available
        }
        Feature::AppIntents => {
            if !profile.has(&Entitlement::AppIntents) {
                return unavailable(CapabilityReason::MissingEntitlement);
            }
            finish_strict(runtime, feature)
        }
        Feature::Widgets => {
            if !profile.has(&Entitlement::Widgets) {
                return unavailable(CapabilityReason::MissingEntitlement);
            }
            finish_strict(runtime, feature)
        }
        Feature::LiveActivities => {
            if !profile.has(&Entitlement::LiveActivities) {
                return unavailable(CapabilityReason::MissingEntitlement);
            }
            finish_strict(runtime, feature)
        }
        Feature::Jit => {
            if !profile.has(&Entitlement::Jit)
                || !runtime.hardware.jit_capable
                || !runtime.os_supports(feature)
                || runtime.probe_failed(feature)
            {
                return degraded(Fallback::Interpreter);
            }
            CapabilityStatus::Available
        }
        Feature::MultipleScenes => {
            if !profile.has(&Entitlement::MultipleScenes)
                || !runtime.os_supports(feature)
                || runtime.probe_failed(feature)
            {
                return degraded(Fallback::SingleScene);
            }
            CapabilityStatus::Available
        }
        Feature::ExternalDisplay => {
            if !profile.has(&Entitlement::ExternalDisplay) {
                return unavailable(CapabilityReason::MissingEntitlement);
            }
            if !runtime.hardware.external_display_supported {
                return unavailable(CapabilityReason::HardwareUnsupported);
            }
            finish_strict(runtime, feature)
        }
        Feature::GpuAcceleration => {
            if !runtime.hardware.gpu_acceleration
                || !runtime.os_supports(feature)
                || runtime.probe_failed(feature)
            {
                return degraded(Fallback::SoftwareGpu);
            }
            CapabilityStatus::Available
        }
        Feature::UrlQrRecovery => {
            if !profile.has(&Entitlement::KeychainAccessGroups) {
                return unavailable(CapabilityReason::MissingEntitlement);
            }
            if let Err(reason) = check_permission(runtime, Permission::Biometrics) {
                return unavailable(reason);
            }
            if !runtime.os_supports(feature) {
                return unavailable(CapabilityReason::OsUnsupported);
            }
            if runtime.probe_failed(feature) {
                return unavailable(CapabilityReason::RuntimeProbeFailed);
            }
            if !profile.has(&Entitlement::AssociatedDomains) {
                return degraded(Fallback::QrRecoveryOnly);
            }
            CapabilityStatus::Available
        }
    }
}

fn distribution_override(distribution: Distribution, feature: Feature) -> Option<CapabilityStatus> {
    match (distribution, feature) {
        (Distribution::Simulator, Feature::BiometricSecrets) => {
            Some(degraded(Fallback::InMemorySecrets))
        }
        (Distribution::Simulator, Feature::Jit) => Some(degraded(Fallback::Interpreter)),
        (Distribution::Simulator, Feature::GpuAcceleration) => {
            Some(degraded(Fallback::SoftwareGpu))
        }
        (Distribution::Simulator, Feature::ICloudBackup) => Some(degraded(Fallback::LocalBackup)),
        (Distribution::Simulator, Feature::FilesBrowser) => {
            Some(degraded(Fallback::LocalFilesBrowser))
        }
        (Distribution::Simulator, Feature::BackgroundKeepAlive) => {
            Some(degraded(Fallback::PausedOnSuspend))
        }
        (Distribution::Simulator, Feature::LocalNetwork)
        | (Distribution::Simulator, Feature::Notifications)
        | (Distribution::Simulator, Feature::ExternalDisplay)
        | (Distribution::Simulator, Feature::UrlQrRecovery) => {
            Some(unavailable(CapabilityReason::UnsupportedDistribution))
        }
        (Distribution::AppStore, Feature::Jit) => {
            Some(unavailable(CapabilityReason::UnsupportedDistribution))
        }
        _ => None,
    }
}

fn check_permission(
    runtime: &RuntimeProbe,
    permission: Permission,
) -> Result<(), CapabilityReason> {
    match runtime.permission(permission) {
        PermissionState::Granted | PermissionState::NotRequired => Ok(()),
        PermissionState::Denied => Err(CapabilityReason::PermissionDenied),
        PermissionState::NotDetermined => Err(CapabilityReason::PermissionNotDetermined),
    }
}

fn finish_strict(runtime: &RuntimeProbe, feature: Feature) -> CapabilityStatus {
    if !runtime.os_supports(feature) {
        return unavailable(CapabilityReason::OsUnsupported);
    }
    if runtime.probe_failed(feature) {
        return unavailable(CapabilityReason::RuntimeProbeFailed);
    }
    CapabilityStatus::Available
}

fn degraded(fallback: Fallback) -> CapabilityStatus {
    CapabilityStatus::Degraded { fallback }
}

fn unavailable(reason: CapabilityReason) -> CapabilityStatus {
    CapabilityStatus::Unavailable { reason }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_required_entitlements() -> Vec<Entitlement> {
        vec![
            Entitlement::KeychainAccessGroups,
            Entitlement::AppGroups,
            Entitlement::ICloud,
            Entitlement::AssociatedDomains,
            Entitlement::AppIntents,
            Entitlement::Widgets,
            Entitlement::LiveActivities,
            Entitlement::PushNotifications,
            Entitlement::BackgroundContinuedProcessing,
            Entitlement::FileProvider,
            Entitlement::Jit,
            Entitlement::MultipleScenes,
            Entitlement::ExternalDisplay,
        ]
    }

    fn capable_hardware() -> HardwareLimits {
        HardwareLimits {
            jit_capable: true,
            gpu_acceleration: true,
            external_display_supported: true,
            memory_tier: MemoryTier::High,
        }
    }

    fn granted_runtime() -> RuntimeProbe {
        let permissions = [
            (Permission::Notifications, PermissionState::Granted),
            (Permission::LocalNetwork, PermissionState::Granted),
            (Permission::Biometrics, PermissionState::Granted),
        ]
        .into_iter()
        .collect();
        RuntimeProbe {
            permissions,
            hardware: capable_hardware(),
            ..RuntimeProbe::default()
        }
    }

    fn fully_capable_paid_profile() -> ProvisioningProfile {
        ProvisioningProfile::with_entitlements(
            Distribution::PaidDeveloper,
            all_required_entitlements(),
        )
    }

    #[test]
    fn explicit_defaults_are_conservative() {
        let hardware = HardwareLimits::default();
        assert!(!hardware.jit_capable);
        assert!(!hardware.gpu_acceleration);
        assert!(!hardware.external_display_supported);
        assert_eq!(hardware.memory_tier, MemoryTier::Constrained);

        let runtime = RuntimeProbe::default();
        assert_eq!(
            runtime.permission(Permission::Notifications),
            PermissionState::NotDetermined
        );
        assert!(runtime.os_supports(Feature::HostHub));
        assert!(!runtime.probe_failed(Feature::HostHub));

        let profile = ProvisioningProfile::new(Distribution::FreeSideload);
        assert!(profile.entitlements().is_empty());
        assert_eq!(profile.distribution(), Distribution::FreeSideload);
    }

    #[test]
    fn simulator_profile_uses_simulator_fallbacks() {
        let profile = ProvisioningProfile::new(Distribution::Simulator);
        let report = probe(&profile, &RuntimeProbe::default());

        assert_eq!(report.distribution(), Distribution::Simulator);
        assert_eq!(report.status(Feature::HostHub), CapabilityStatus::Available);
        assert_eq!(
            report.status(Feature::BiometricSecrets),
            degraded(Fallback::InMemorySecrets)
        );
        assert_eq!(report.status(Feature::Jit), degraded(Fallback::Interpreter));
        assert_eq!(
            report.status(Feature::GpuAcceleration),
            degraded(Fallback::SoftwareGpu)
        );
        assert_eq!(
            report.status(Feature::ICloudBackup),
            degraded(Fallback::LocalBackup)
        );
        assert_eq!(
            report.status(Feature::FilesBrowser),
            degraded(Fallback::LocalFilesBrowser)
        );
        assert_eq!(
            report.status(Feature::BackgroundKeepAlive),
            degraded(Fallback::PausedOnSuspend)
        );
        assert_eq!(
            report.status(Feature::LocalNetwork),
            unavailable(CapabilityReason::UnsupportedDistribution)
        );
        assert_eq!(
            report.status(Feature::Notifications),
            unavailable(CapabilityReason::UnsupportedDistribution)
        );
        assert_eq!(
            report.status(Feature::ExternalDisplay),
            unavailable(CapabilityReason::UnsupportedDistribution)
        );
        assert_eq!(
            report.status(Feature::UrlQrRecovery),
            unavailable(CapabilityReason::UnsupportedDistribution)
        );
        assert_eq!(
            report.status(Feature::AppIntents),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::Widgets),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::LiveActivities),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::MultipleScenes),
            degraded(Fallback::SingleScene)
        );
    }

    #[test]
    fn free_sideload_profile_degrades_or_disables_unentitled_features() {
        let profile = ProvisioningProfile::with_entitlements(
            Distribution::FreeSideload,
            [
                Entitlement::KeychainAccessGroups,
                Entitlement::AppIntents,
                Entitlement::Widgets,
                Entitlement::LiveActivities,
                Entitlement::PushNotifications,
            ],
        );
        let runtime = RuntimeProbe {
            permissions: granted_runtime().permissions,
            hardware: HardwareLimits {
                jit_capable: true,
                gpu_acceleration: true,
                external_display_supported: true,
                memory_tier: MemoryTier::Standard,
            },
            ..RuntimeProbe::default()
        };
        let report = probe(&profile, &runtime);

        assert_eq!(
            report.status(Feature::BiometricSecrets),
            CapabilityStatus::Available
        );
        assert_eq!(
            report.status(Feature::LocalNetwork),
            CapabilityStatus::Available
        );
        assert_eq!(report.status(Feature::HostHub), CapabilityStatus::Available);
        assert_eq!(
            report.status(Feature::Notifications),
            CapabilityStatus::Available
        );
        assert_eq!(
            report.status(Feature::AppIntents),
            CapabilityStatus::Available
        );
        assert_eq!(report.status(Feature::Widgets), CapabilityStatus::Available);
        assert_eq!(
            report.status(Feature::LiveActivities),
            CapabilityStatus::Available
        );
        assert_eq!(
            report.status(Feature::GpuAcceleration),
            CapabilityStatus::Available
        );
        assert_eq!(
            report.status(Feature::BackgroundKeepAlive),
            degraded(Fallback::PausedOnSuspend)
        );
        assert_eq!(
            report.status(Feature::ICloudBackup),
            degraded(Fallback::LocalBackup)
        );
        assert_eq!(
            report.status(Feature::FilesBrowser),
            degraded(Fallback::LocalFilesBrowser)
        );
        assert_eq!(report.status(Feature::Jit), degraded(Fallback::Interpreter));
        assert_eq!(
            report.status(Feature::MultipleScenes),
            degraded(Fallback::SingleScene)
        );
        assert_eq!(
            report.status(Feature::ExternalDisplay),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::UrlQrRecovery),
            degraded(Fallback::QrRecoveryOnly)
        );
    }

    #[test]
    fn paid_developer_profile_with_all_declared_entitlements_is_fully_available() {
        let report = probe(&fully_capable_paid_profile(), &granted_runtime());
        for feature in Feature::ALL {
            assert_eq!(
                report.status(feature),
                CapabilityStatus::Available,
                "{feature:?} should be available"
            );
        }
        assert_eq!(report.statuses().len(), Feature::ALL.len());
    }

    #[test]
    fn paid_distribution_does_not_invent_missing_entitlements() {
        let profile = ProvisioningProfile::new(Distribution::PaidDeveloper);
        let report = probe(&profile, &granted_runtime());

        assert_eq!(
            report.status(Feature::BiometricSecrets),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::Notifications),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::AppIntents),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::Widgets),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::LiveActivities),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::ExternalDisplay),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(report.status(Feature::Jit), degraded(Fallback::Interpreter));
        assert_eq!(
            report.status(Feature::ICloudBackup),
            degraded(Fallback::LocalBackup)
        );
        assert_eq!(
            report.status(Feature::FilesBrowser),
            degraded(Fallback::LocalFilesBrowser)
        );
        assert_eq!(
            report.status(Feature::BackgroundKeepAlive),
            degraded(Fallback::PausedOnSuspend)
        );
        assert_eq!(
            report.status(Feature::MultipleScenes),
            degraded(Fallback::SingleScene)
        );
        assert_eq!(
            report.status(Feature::UrlQrRecovery),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        // Features without a profile entitlement requirement still work when
        // their runtime requirements are met.
        assert_eq!(
            report.status(Feature::LocalNetwork),
            CapabilityStatus::Available
        );
        assert_eq!(report.status(Feature::HostHub), CapabilityStatus::Available);
        assert_eq!(
            report.status(Feature::GpuAcceleration),
            CapabilityStatus::Available
        );
    }

    #[test]
    fn paid_profile_requires_app_group_and_file_provider_for_full_files() {
        let mut entitlements = all_required_entitlements();
        entitlements.retain(|entitlement| *entitlement != Entitlement::FileProvider);
        let profile =
            ProvisioningProfile::with_entitlements(Distribution::PaidDeveloper, entitlements);
        assert_eq!(
            probe(&profile, &granted_runtime()).status(Feature::FilesBrowser),
            degraded(Fallback::LocalFilesBrowser)
        );

        let mut entitlements = all_required_entitlements();
        entitlements.retain(|entitlement| *entitlement != Entitlement::AppGroups);
        let profile =
            ProvisioningProfile::with_entitlements(Distribution::PaidDeveloper, entitlements);
        assert_eq!(
            probe(&profile, &granted_runtime()).status(Feature::FilesBrowser),
            degraded(Fallback::LocalFilesBrowser)
        );
    }

    #[test]
    fn cloudkit_alone_enables_icloud_backup_fallback_choice() {
        let profile = ProvisioningProfile::with_entitlements(
            Distribution::PaidDeveloper,
            [Entitlement::CloudKit],
        );
        let report = probe(&profile, &granted_runtime());
        assert_eq!(
            report.status(Feature::ICloudBackup),
            CapabilityStatus::Available
        );

        let profile = ProvisioningProfile::with_entitlements(
            Distribution::PaidDeveloper,
            [Entitlement::ICloud],
        );
        let report = probe(&profile, &granted_runtime());
        assert_eq!(
            report.status(Feature::ICloudBackup),
            CapabilityStatus::Available
        );

        // A custom look-alike key never substitutes for the declared CloudKit
        // entitlement.
        let profile = ProvisioningProfile::with_entitlements(
            Distribution::PaidDeveloper,
            [Entitlement::Custom(
                "com.apple.developer.icloud-services".to_owned(),
            )],
        );
        assert_eq!(
            probe(&profile, &granted_runtime()).status(Feature::ICloudBackup),
            degraded(Fallback::LocalBackup)
        );
    }

    #[test]
    fn notifications_permission_states_are_distinct() {
        let profile = ProvisioningProfile::with_entitlements(
            Distribution::PaidDeveloper,
            [Entitlement::PushNotifications],
        );

        let missing = probe(
            &profile,
            &RuntimeProbe {
                hardware: capable_hardware(),
                ..RuntimeProbe::default()
            },
        );
        assert_eq!(
            missing.status(Feature::Notifications),
            unavailable(CapabilityReason::PermissionNotDetermined)
        );

        let not_determined = probe(
            &profile,
            &RuntimeProbe {
                permissions: [(Permission::Notifications, PermissionState::NotDetermined)]
                    .into_iter()
                    .collect(),
                hardware: capable_hardware(),
                ..RuntimeProbe::default()
            },
        );
        assert_eq!(
            not_determined.status(Feature::Notifications),
            unavailable(CapabilityReason::PermissionNotDetermined)
        );

        let denied = probe(
            &profile,
            &RuntimeProbe {
                permissions: [(Permission::Notifications, PermissionState::Denied)]
                    .into_iter()
                    .collect(),
                hardware: capable_hardware(),
                ..RuntimeProbe::default()
            },
        );
        assert_eq!(
            denied.status(Feature::Notifications),
            unavailable(CapabilityReason::PermissionDenied)
        );

        let granted = probe(
            &profile,
            &RuntimeProbe {
                permissions: [(Permission::Notifications, PermissionState::Granted)]
                    .into_iter()
                    .collect(),
                hardware: capable_hardware(),
                ..RuntimeProbe::default()
            },
        );
        assert_eq!(
            granted.status(Feature::Notifications),
            CapabilityStatus::Available
        );

        let not_required = probe(
            &profile,
            &RuntimeProbe {
                permissions: [(Permission::Notifications, PermissionState::NotRequired)]
                    .into_iter()
                    .collect(),
                hardware: capable_hardware(),
                ..RuntimeProbe::default()
            },
        );
        assert_eq!(
            not_required.status(Feature::Notifications),
            CapabilityStatus::Available
        );
    }

    #[test]
    fn permission_checks_do_not_override_missing_entitlements() {
        let profile = ProvisioningProfile::new(Distribution::PaidDeveloper);
        let runtime = RuntimeProbe {
            permissions: [
                (Permission::Notifications, PermissionState::Denied),
                (Permission::Biometrics, PermissionState::Denied),
            ]
            .into_iter()
            .collect(),
            hardware: capable_hardware(),
            ..RuntimeProbe::default()
        };
        let report = probe(&profile, &runtime);
        assert_eq!(
            report.status(Feature::Notifications),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::BiometricSecrets),
            unavailable(CapabilityReason::MissingEntitlement)
        );
        assert_eq!(
            report.status(Feature::LocalNetwork),
            unavailable(CapabilityReason::PermissionNotDetermined)
        );
    }

    #[test]
    fn local_network_permission_states_are_distinct() {
        let profile = ProvisioningProfile::new(Distribution::PaidDeveloper);
        let runtime = |state| RuntimeProbe {
            permissions: [(Permission::LocalNetwork, state)].into_iter().collect(),
            hardware: capable_hardware(),
            ..RuntimeProbe::default()
        };
        assert_eq!(
            probe(&profile, &runtime(PermissionState::NotDetermined)).status(Feature::LocalNetwork),
            unavailable(CapabilityReason::PermissionNotDetermined)
        );
        assert_eq!(
            probe(&profile, &runtime(PermissionState::Denied)).status(Feature::LocalNetwork),
            unavailable(CapabilityReason::PermissionDenied)
        );
        assert_eq!(
            probe(&profile, &runtime(PermissionState::Granted)).status(Feature::LocalNetwork),
            CapabilityStatus::Available
        );
    }

    #[test]
    fn app_store_has_no_jit_path_even_when_hardware_and_profile_are_capable() {
        let profile = ProvisioningProfile::with_entitlements(
            Distribution::AppStore,
            all_required_entitlements(),
        );
        let report = probe(&profile, &granted_runtime());
        assert_eq!(
            report.status(Feature::Jit),
            unavailable(CapabilityReason::UnsupportedDistribution)
        );
        // Other entitlements still work on App Store distributions.
        assert_eq!(
            report.status(Feature::ICloudBackup),
            CapabilityStatus::Available
        );
    }

    #[test]
    fn jit_degrades_to_interpreter_when_unentitled_incapable_or_probe_fails() {
        let entitled =
            ProvisioningProfile::with_entitlements(Distribution::PaidDeveloper, [Entitlement::Jit]);
        assert_eq!(
            probe(
                &entitled,
                &RuntimeProbe {
                    hardware: HardwareLimits {
                        jit_capable: true,
                        ..RuntimeProbe::default().hardware
                    },
                    ..RuntimeProbe::default()
                },
            )
            .status(Feature::Jit),
            CapabilityStatus::Available
        );

        // Entitled but not hardware capable.
        assert_eq!(
            probe(&entitled, &RuntimeProbe::default()).status(Feature::Jit),
            degraded(Fallback::Interpreter)
        );

        // Capable but not entitled.
        let unentitled = ProvisioningProfile::new(Distribution::PaidDeveloper);
        assert_eq!(
            probe(
                &unentitled,
                &RuntimeProbe {
                    hardware: capable_hardware(),
                    ..RuntimeProbe::default()
                },
            )
            .status(Feature::Jit),
            degraded(Fallback::Interpreter)
        );

        // Capable and entitled, but the launch probe failed.
        let probe_failed = RuntimeProbe {
            hardware: capable_hardware(),
            probe_failures: [Feature::Jit].into_iter().collect(),
            ..RuntimeProbe::default()
        };
        assert_eq!(
            probe(&entitled, &probe_failed).status(Feature::Jit),
            degraded(Fallback::Interpreter)
        );

        // Capable and entitled, but OS unsupported.
        let os_unsupported = RuntimeProbe {
            hardware: capable_hardware(),
            os_support: [(Feature::Jit, false)].into_iter().collect(),
            ..RuntimeProbe::default()
        };
        assert_eq!(
            probe(&entitled, &os_unsupported).status(Feature::Jit),
            degraded(Fallback::Interpreter)
        );
    }

    #[test]
    fn gpu_falls_back_to_software_on_unsupported_hardware() {
        let profile = ProvisioningProfile::new(Distribution::PaidDeveloper);
        assert_eq!(
            probe(&profile, &RuntimeProbe::default()).status(Feature::GpuAcceleration),
            degraded(Fallback::SoftwareGpu)
        );

        let probed_failed = RuntimeProbe {
            hardware: capable_hardware(),
            probe_failures: [Feature::GpuAcceleration].into_iter().collect(),
            ..RuntimeProbe::default()
        };
        assert_eq!(
            probe(&profile, &probed_failed).status(Feature::GpuAcceleration),
            degraded(Fallback::SoftwareGpu)
        );

        let os_unsupported = RuntimeProbe {
            hardware: capable_hardware(),
            os_support: [(Feature::GpuAcceleration, false)].into_iter().collect(),
            ..RuntimeProbe::default()
        };
        assert_eq!(
            probe(&profile, &os_unsupported).status(Feature::GpuAcceleration),
            degraded(Fallback::SoftwareGpu)
        );
    }

    #[test]
    fn background_and_scenes_fall_back_when_entitled_but_probe_fails() {
        let profile = fully_capable_paid_profile();

        let probe_failed = RuntimeProbe {
            permissions: granted_runtime().permissions,
            hardware: capable_hardware(),
            probe_failures: [Feature::BackgroundKeepAlive, Feature::MultipleScenes]
                .into_iter()
                .collect(),
            ..RuntimeProbe::default()
        };
        let report = probe(&profile, &probe_failed);
        assert_eq!(
            report.status(Feature::BackgroundKeepAlive),
            degraded(Fallback::PausedOnSuspend)
        );
        assert_eq!(
            report.status(Feature::MultipleScenes),
            degraded(Fallback::SingleScene)
        );

        let os_unsupported = RuntimeProbe {
            permissions: granted_runtime().permissions,
            hardware: capable_hardware(),
            os_support: [
                (Feature::BackgroundKeepAlive, false),
                (Feature::MultipleScenes, false),
            ]
            .into_iter()
            .collect(),
            ..RuntimeProbe::default()
        };
        let report = probe(&profile, &os_unsupported);
        assert_eq!(
            report.status(Feature::BackgroundKeepAlive),
            degraded(Fallback::PausedOnSuspend)
        );
        assert_eq!(
            report.status(Feature::MultipleScenes),
            degraded(Fallback::SingleScene)
        );
    }

    #[test]
    fn missing_multi_scene_entitlement_falls_back_to_single_scene() {
        let mut entitlements = all_required_entitlements();
        entitlements.retain(|entitlement| *entitlement != Entitlement::MultipleScenes);
        let profile =
            ProvisioningProfile::with_entitlements(Distribution::PaidDeveloper, entitlements);
        let report = probe(&profile, &granted_runtime());
        assert_eq!(
            report.status(Feature::MultipleScenes),
            degraded(Fallback::SingleScene)
        );
    }

    #[test]
    fn runtime_probe_failure_disables_strict_features() {
        let profile = fully_capable_paid_profile();
        let runtime = RuntimeProbe {
            permissions: granted_runtime().permissions,
            hardware: capable_hardware(),
            probe_failures: [
                Feature::HostHub,
                Feature::LocalNetwork,
                Feature::BiometricSecrets,
                Feature::Notifications,
                Feature::AppIntents,
                Feature::Widgets,
                Feature::LiveActivities,
                Feature::ExternalDisplay,
                Feature::UrlQrRecovery,
                Feature::Jit,
                Feature::ICloudBackup,
                Feature::FilesBrowser,
                Feature::GpuAcceleration,
            ]
            .into_iter()
            .collect(),
            ..RuntimeProbe::default()
        };
        let report = probe(&profile, &runtime);
        for feature in [
            Feature::HostHub,
            Feature::LocalNetwork,
            Feature::BiometricSecrets,
            Feature::Notifications,
            Feature::AppIntents,
            Feature::Widgets,
            Feature::LiveActivities,
            Feature::ExternalDisplay,
            Feature::UrlQrRecovery,
        ] {
            assert_eq!(
                report.status(feature),
                unavailable(CapabilityReason::RuntimeProbeFailed),
                "{feature:?}"
            );
        }
        // Features with fallbacks keep their degraded behavior.
        assert_eq!(report.status(Feature::Jit), degraded(Fallback::Interpreter));
        assert_eq!(
            report.status(Feature::ICloudBackup),
            degraded(Fallback::LocalBackup)
        );
        assert_eq!(
            report.status(Feature::FilesBrowser),
            degraded(Fallback::LocalFilesBrowser)
        );
        assert_eq!(
            report.status(Feature::GpuAcceleration),
            degraded(Fallback::SoftwareGpu)
        );
    }

    #[test]
    fn os_unsupported_disables_strict_features_with_reason() {
        let profile = fully_capable_paid_profile();
        let runtime = RuntimeProbe {
            permissions: granted_runtime().permissions,
            hardware: capable_hardware(),
            os_support: [
                (Feature::HostHub, false),
                (Feature::AppIntents, false),
                (Feature::Widgets, false),
                (Feature::LiveActivities, false),
            ]
            .into_iter()
            .collect(),
            ..RuntimeProbe::default()
        };
        let report = probe(&profile, &runtime);
        for feature in [
            Feature::HostHub,
            Feature::AppIntents,
            Feature::Widgets,
            Feature::LiveActivities,
        ] {
            assert_eq!(
                report.status(feature),
                unavailable(CapabilityReason::OsUnsupported),
                "{feature:?}"
            );
        }
    }

    #[test]
    fn external_display_reports_hardware_and_entitlement_reasons() {
        let profile = fully_capable_paid_profile();
        let runtime = RuntimeProbe {
            permissions: granted_runtime().permissions,
            hardware: HardwareLimits {
                external_display_supported: false,
                ..capable_hardware()
            },
            ..RuntimeProbe::default()
        };
        assert_eq!(
            probe(&profile, &runtime).status(Feature::ExternalDisplay),
            unavailable(CapabilityReason::HardwareUnsupported)
        );
    }

    #[test]
    fn entitlement_key_parsing_validates_and_preserves_custom_keys() {
        assert_eq!(
            Entitlement::from_key("keychain-access-groups").unwrap(),
            Entitlement::KeychainAccessGroups
        );
        assert_eq!(
            Entitlement::from_key("  aps-environment  ").unwrap(),
            Entitlement::PushNotifications
        );
        assert_eq!(
            Entitlement::from_key("net.example.custom-entitlement").unwrap(),
            Entitlement::Custom("net.example.custom-entitlement".to_owned())
        );
        assert_eq!(
            Entitlement::from_key("jit").unwrap().key(),
            "com.apple.developer.jit"
        );
        assert_eq!(
            Entitlement::Custom("net.example.custom-entitlement".to_owned()).key(),
            "net.example.custom-entitlement"
        );

        let empty = Entitlement::from_key("   ").unwrap_err();
        assert_eq!(empty.key(), "   ");
        let embedded = Entitlement::from_key("bad key").unwrap_err();
        assert_eq!(embedded.key(), "bad key");
        let control = Entitlement::from_key("bad\u{0007}key").unwrap_err();
        assert_eq!(control.key(), "bad\u{0007}key");
        assert!(Entitlement::from_key("").is_err());

        let profile = ProvisioningProfile::from_entitlement_keys(
            Distribution::FreeSideload,
            [
                "keychain-access-groups",
                "keychain-access-groups",
                "net.example.custom-entitlement",
            ],
        )
        .unwrap();
        assert_eq!(profile.entitlements().len(), 2);
        assert!(profile.has(&Entitlement::KeychainAccessGroups));
        assert!(profile.has(&Entitlement::Custom(
            "net.example.custom-entitlement".to_owned()
        )));

        let error =
            ProvisioningProfile::from_entitlement_keys(Distribution::PaidDeveloper, ["bad key"])
                .unwrap_err();
        assert_eq!(error.key(), "bad key");
    }

    #[test]
    fn unknown_or_custom_entitlements_do_not_satisfy_known_requirements() {
        let profile = ProvisioningProfile::with_entitlements(
            Distribution::PaidDeveloper,
            [
                Entitlement::Custom("com.apple.developer.jit".to_owned()),
                Entitlement::Custom("net.example.icloud".to_owned()),
            ],
        );
        let report = probe(&profile, &granted_runtime());
        assert_eq!(report.status(Feature::Jit), degraded(Fallback::Interpreter));
        assert_eq!(
            report.status(Feature::ICloudBackup),
            degraded(Fallback::LocalBackup)
        );
    }

    #[test]
    fn url_qr_recovery_uses_qr_fallback_without_associated_domains() {
        let profile = ProvisioningProfile::with_entitlements(
            Distribution::FreeSideload,
            [Entitlement::KeychainAccessGroups],
        );
        let runtime = RuntimeProbe {
            permissions: [(Permission::Biometrics, PermissionState::Granted)]
                .into_iter()
                .collect(),
            hardware: capable_hardware(),
            ..RuntimeProbe::default()
        };
        assert_eq!(
            probe(&profile, &runtime).status(Feature::UrlQrRecovery),
            degraded(Fallback::QrRecoveryOnly)
        );

        // Without keychain there is no recovery fallback at all.
        let profile = ProvisioningProfile::with_entitlements(
            Distribution::FreeSideload,
            [Entitlement::AssociatedDomains],
        );
        assert_eq!(
            probe(&profile, &runtime).status(Feature::UrlQrRecovery),
            unavailable(CapabilityReason::MissingEntitlement)
        );

        let denied = RuntimeProbe {
            permissions: [(Permission::Biometrics, PermissionState::Denied)]
                .into_iter()
                .collect(),
            ..runtime
        };
        let profile = ProvisioningProfile::with_entitlements(
            Distribution::FreeSideload,
            [
                Entitlement::KeychainAccessGroups,
                Entitlement::AssociatedDomains,
            ],
        );
        assert_eq!(
            probe(&profile, &denied).status(Feature::UrlQrRecovery),
            unavailable(CapabilityReason::PermissionDenied)
        );
    }

    #[test]
    fn entitlement_order_does_not_change_the_report() {
        let forward = ProvisioningProfile::with_entitlements(
            Distribution::PaidDeveloper,
            all_required_entitlements(),
        );
        let mut reverse_entitlements = all_required_entitlements();
        reverse_entitlements.reverse();
        let reverse = ProvisioningProfile::with_entitlements(
            Distribution::PaidDeveloper,
            reverse_entitlements,
        );
        assert_eq!(forward, reverse);

        let runtime = granted_runtime();
        let report = probe(&forward, &runtime);
        assert_eq!(probe(&reverse, &runtime), report);
        assert_eq!(
            report.statuses().keys().copied().collect::<Vec<_>>(),
            Feature::ALL
        );
        assert_eq!(report.statuses().values().len(), Feature::ALL.len());
    }

    #[test]
    fn repeated_probes_are_deterministic_and_do_not_mutate_inputs() {
        let profile = fully_capable_paid_profile();
        let runtime = RuntimeProbe {
            permissions: [
                (Permission::Notifications, PermissionState::Denied),
                (Permission::LocalNetwork, PermissionState::Granted),
                (Permission::Biometrics, PermissionState::Granted),
            ]
            .into_iter()
            .collect(),
            hardware: capable_hardware(),
            probe_failures: [Feature::Widgets].into_iter().collect(),
            ..RuntimeProbe::default()
        };
        let profile_before = profile.clone();
        let runtime_before = runtime.clone();

        let first = probe(&profile, &runtime);
        let second = probe(&profile, &runtime);
        assert_eq!(first, second);
        assert_eq!(profile, profile_before);
        assert_eq!(runtime, runtime_before);
        assert_eq!(
            first.status(Feature::Notifications),
            unavailable(CapabilityReason::PermissionDenied)
        );
        assert_eq!(
            first.status(Feature::Widgets),
            unavailable(CapabilityReason::RuntimeProbeFailed)
        );
    }

    #[test]
    fn status_helpers_expose_fallback_and_reason() {
        let available = CapabilityStatus::Available;
        assert!(available.is_available());
        assert_eq!(available.fallback(), None);
        assert_eq!(available.unavailable_reason(), None);

        let fallback = degraded(Fallback::Interpreter);
        assert!(!fallback.is_available());
        assert_eq!(fallback.fallback(), Some(Fallback::Interpreter));
        assert_eq!(fallback.unavailable_reason(), None);

        let unavailable_status = unavailable(CapabilityReason::MissingEntitlement);
        assert!(!unavailable_status.is_available());
        assert_eq!(unavailable_status.fallback(), None);
        assert_eq!(
            unavailable_status.unavailable_reason(),
            Some(CapabilityReason::MissingEntitlement)
        );
    }

    #[test]
    fn ad_hoc_and_enterprise_distributions_follow_explicit_entitlements() {
        for distribution in [Distribution::AdHoc, Distribution::Enterprise] {
            let profile =
                ProvisioningProfile::with_entitlements(distribution, all_required_entitlements());
            let report = probe(&profile, &granted_runtime());
            assert_eq!(report.distribution(), distribution);
            for feature in Feature::ALL {
                assert_eq!(
                    report.status(feature),
                    CapabilityStatus::Available,
                    "{distribution:?} {feature:?}"
                );
            }
        }
    }
}
