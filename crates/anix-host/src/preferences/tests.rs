use std::path::Path;

use super::*;
use crate::inventory::SCHEMA_VERSION;

fn defaults() -> AccountDefaults {
    AccountDefaults {
        version: PREFERENCES_VERSION,
        linux_login: Some("anix".to_string()),
        mac_login: Some("winona".to_string()),
        projects_dir: Some("~/Projects".to_string()),
        time_zone: Some("Europe/Amsterdam".to_string()),
        modules: vec!["base".to_string(), "ios-userland".to_string()],
        packages: vec!["jq".to_string(), "ripgrep".to_string()],
        integrations: Integrations {
            tailscale: true,
            rex: true,
            cache: CacheIntegration {
                enabled: true,
                substituter: Some("https://cache.example".to_string()),
            },
            remote_builder: RemoteBuilderIntegration {
                enabled: true,
                host: Some("amac".to_string()),
            },
        },
        git: GitPreferences {
            user_name: Some("Winona".to_string()),
            user_email: Some("winona@example.com".to_string()),
            default_branch: Some("main".to_string()),
            sign_commits: true,
        },
        secrets: vec!["secrets/aphone.yaml".to_string()],
    }
}

fn repository(id: &str) -> ConfigRepository {
    ConfigRepository::new(RepositoryId::parse(id).unwrap(), format!("Repository {id}"))
}

fn existing_host(name: &str) -> Host {
    Host {
        name: name.to_string(),
        class: Class::Ios,
        system: Some("aarch64-linux".to_string()),
        roles: Vec::new(),
        tags: Vec::new(),
        modules: vec!["custom".to_string()],
        secrets: Vec::new(),
        deploy: None,
    }
}

#[test]
fn defaults_seed_a_new_host_entry() {
    let defaults = defaults();
    let mut inventory = Inventory::default();
    let preferences = defaults
        .apply_to_new_host(
            &mut inventory,
            "aphone",
            Class::Ios,
            Some("aarch64-linux".to_string()),
        )
        .unwrap();

    assert_eq!(inventory.hosts.len(), 1);
    let host = &inventory.hosts[0];
    assert_eq!(host.name, "aphone");
    assert_eq!(host.class, Class::Ios);
    assert_eq!(host.modules, defaults.modules);
    assert_eq!(host.secrets, defaults.secrets);
    assert!(host.roles.is_empty());

    assert_eq!(preferences.login.as_deref(), Some("anix"));
    assert_eq!(preferences.projects_dir, defaults.projects_dir);
    assert_eq!(preferences.packages, defaults.packages);
    assert_eq!(preferences.integrations, defaults.integrations);
}

#[test]
fn darwin_hosts_take_the_mac_login() {
    let defaults = defaults();
    let mut inventory = Inventory::default();
    let preferences = defaults
        .apply_to_new_host(
            &mut inventory,
            "amini",
            Class::Darwin,
            Some("aarch64-darwin".to_string()),
        )
        .unwrap();
    assert_eq!(preferences.login.as_deref(), Some("winona"));
}

#[test]
fn defaults_never_rewrite_an_existing_host() {
    let defaults = defaults();
    let mut inventory = Inventory {
        version: SCHEMA_VERSION,
        hosts: vec![existing_host("aphone")],
    };
    let before = inventory.clone();
    let error = defaults
        .apply_to_new_host(
            &mut inventory,
            "aphone",
            Class::Ios,
            Some("aarch64-linux".to_string()),
        )
        .unwrap_err();
    assert_eq!(
        error,
        PreferencesError::HostExists {
            name: "aphone".to_string()
        }
    );
    assert_eq!(inventory, before);
    assert_eq!(inventory.hosts[0].modules, ["custom".to_string()]);
}

#[test]
fn an_invalid_host_name_is_refused() {
    let mut inventory = Inventory::default();
    let error = defaults()
        .apply_to_new_host(&mut inventory, "Phone", Class::Ios, None)
        .unwrap_err();
    assert!(matches!(error, PreferencesError::InvalidHostName { .. }));
    assert!(inventory.hosts.is_empty());
}

#[test]
fn valid_defaults_validate() {
    defaults().validate().unwrap();
}

#[test]
fn duplicate_and_invalid_defaults_fail_validation() {
    let mut defaults = defaults();
    defaults.modules = vec!["base".to_string(), "base".to_string()];
    defaults.packages = vec!["jq".to_string(), "jq".to_string()];
    defaults.secrets = vec![
        "secrets/aphone.yaml".to_string(),
        "secrets/aphone.yaml".to_string(),
        "not-a-secret".to_string(),
    ];
    defaults.git.user_email = Some("nope".to_string());
    defaults.integrations.cache = CacheIntegration {
        enabled: true,
        substituter: None,
    };
    defaults.integrations.remote_builder = RemoteBuilderIntegration {
        enabled: true,
        host: None,
    };
    defaults.time_zone = Some(String::new());

    let errors = defaults.validate().unwrap_err();
    for expected in [
        PreferencesError::DuplicateName {
            field: "modules",
            name: "base".to_string(),
        },
        PreferencesError::DuplicateName {
            field: "packages",
            name: "jq".to_string(),
        },
        PreferencesError::DuplicateName {
            field: "secrets",
            name: "secrets/aphone.yaml".to_string(),
        },
        PreferencesError::InvalidSecret {
            secret: "not-a-secret".to_string(),
        },
        PreferencesError::InvalidEmail {
            email: "nope".to_string(),
        },
        PreferencesError::CacheWithoutSubstituter,
        PreferencesError::RemoteBuilderWithoutHost,
        PreferencesError::EmptySetting { field: "time_zone" },
    ] {
        assert!(errors.contains(&expected), "missing {expected:?}: {errors:?}");
    }
}

#[test]
fn defaults_round_trip_through_toml() {
    let defaults = defaults();
    let text = toml::to_string(&defaults).unwrap();
    assert_eq!(toml::from_str::<AccountDefaults>(&text).unwrap(), defaults);
}

#[test]
fn repository_ids_are_single_safe_components() {
    for valid in ["one", "repo-2", "0day", "a"] {
        RepositoryId::parse(valid).unwrap();
    }
    for invalid in ["", "One", "one/two", "..", "-one", "one-", "one.two"] {
        assert!(
            matches!(
                RepositoryId::parse(invalid),
                Err(NamespaceError::InvalidRepositoryId { .. })
            ),
            "{invalid:?} should be invalid"
        );
    }
}

#[test]
fn repositories_get_disjoint_namespaces() {
    let base = Path::new("/var/app");
    let one = repository("one").namespace(base).with_guest("aphone").unwrap();
    let two = repository("two").namespace(base).with_guest("aphone").unwrap();
    one.validate().unwrap();
    two.validate().unwrap();
    validate_isolation(&[one.clone(), two]).unwrap();

    assert_eq!(one.checkout, Path::new("/var/app/repositories/one/checkout"));
    assert_eq!(
        one.local_overrides,
        Path::new("/var/app/repositories/one/local/preferences.toml")
    );
    let guest = one.guest("aphone").unwrap();
    assert_eq!(
        guest.rootfs,
        Path::new("/var/app/repositories/one/guests/aphone/rootfs")
    );
    assert_eq!(
        guest.home,
        Path::new("/var/app/repositories/one/guests/aphone/home")
    );
    assert_eq!(
        guest.store,
        Path::new("/var/app/repositories/one/guests/aphone/store")
    );
}

#[test]
fn overlapping_paths_fail_validation() {
    let mut namespace = repository("one").namespace(Path::new("/var/app"));
    namespace.runtime = namespace.checkout.join("run");
    let errors = namespace.validate().unwrap_err();
    assert!(errors
        .iter()
        .any(|error| matches!(error, NamespaceError::Overlap { .. })));

    let mut escaping = repository("one").namespace(Path::new("/var/app"));
    escaping.logs = PathBuf::from("/elsewhere/logs");
    let errors = escaping.validate().unwrap_err();
    assert!(errors
        .iter()
        .any(|error| matches!(error, NamespaceError::NotUnderRoot { .. })));
}

#[test]
fn two_namespaces_at_the_same_root_overlap() {
    let one = repository("one").namespace(Path::new("/var/app"));
    let errors = validate_isolation(&[one.clone(), one]).unwrap_err();
    assert_eq!(
        errors,
        [NamespaceError::Overlap {
            first: PathBuf::from("/var/app/repositories/one"),
            second: PathBuf::from("/var/app/repositories/one"),
        }]
    );
}

#[test]
fn an_invalid_guest_host_is_refused() {
    let namespace = repository("one").namespace(Path::new("/var/app"));
    let error = namespace.with_guest("../escape").unwrap_err();
    assert!(matches!(error, NamespaceError::InvalidHost { .. }));
}

#[test]
fn a_dirty_checkout_offers_every_choice() {
    let current = repository("one");
    let target = repository("two");
    let mut plan = switch_repo(Some(&current), &target, true, false).unwrap();
    assert!(plan.requires_dirty_resolution());
    assert!(plan.steps().contains(&SwitchStep::ResolveDirtyRepo));
    assert_eq!(plan.dirty_choices(), &DirtyChoice::ALL);

    // Cancel aborts without changing the plan.
    assert_eq!(
        plan.resolve_dirty(DirtyChoice::Cancel).unwrap_err(),
        SwitchError::Cancelled
    );
    assert!(plan.requires_dirty_resolution());

    let mut pointer = ActivePointer::new(Some(current.id().clone()));
    assert_eq!(
        plan.commit(&mut pointer).unwrap_err(),
        SwitchError::DirtyRepoUnresolved
    );

    plan.resolve_dirty(DirtyChoice::Stash).unwrap();
    assert_eq!(plan.dirty_resolution(), Some(DirtyChoice::Stash));
    plan.commit(&mut pointer).unwrap();
    assert_eq!(pointer.active(), Some(target.id()));
}

#[test]
fn running_guests_must_stop_first() {
    let current = repository("one");
    let target = repository("two");
    let mut plan = switch_repo(Some(&current), &target, false, true).unwrap();
    assert!(plan.requires_guest_stop());
    assert_eq!(plan.steps()[0], SwitchStep::StopGuests);

    let mut pointer = ActivePointer::new(Some(current.id().clone()));
    assert_eq!(
        plan.commit(&mut pointer).unwrap_err(),
        SwitchError::GuestsRunning
    );
    plan.guests_stopped();
    assert!(!plan.requires_guest_stop());
    plan.commit(&mut pointer).unwrap();
    assert_eq!(pointer.active(), Some(target.id()));
}

#[test]
fn the_pointer_switches_atomically() {
    let one = repository("one");
    let two = repository("two");
    let mut pointer = ActivePointer::new(Some(one.id().clone()));

    let plan = switch_repo(Some(&one), &two, false, false).unwrap();
    let outcome = plan.commit(&mut pointer).unwrap();
    assert_eq!(outcome.previous.as_ref(), Some(one.id()));
    assert_eq!(&outcome.active, two.id());
    assert_eq!(pointer.active(), Some(two.id()));

    // A plan made before the switch cannot overwrite the newer pointer.
    let stale = switch_repo(Some(&one), &two, false, false).unwrap();
    assert!(matches!(
        stale.commit(&mut pointer),
        Err(SwitchError::StalePointer { .. })
    ));
    assert_eq!(pointer.active(), Some(two.id()));

    // The direct update replaces the whole value.
    assert_eq!(pointer.switch_to(one.id().clone()), Some(two.id().clone()));
    assert_eq!(pointer.active(), Some(one.id()));
}

#[test]
fn switching_to_the_active_repository_is_refused() {
    let one = repository("one");
    let error = switch_repo(Some(&one), &one, false, false).unwrap_err();
    assert_eq!(
        error,
        SwitchError::AlreadyActive {
            id: "one".to_string()
        }
    );
}

#[test]
fn switching_leaves_the_old_namespace_untouched() {
    let base =
        std::env::temp_dir().join(format!("anix-host-preferences-{}", std::process::id()));
    let one = repository("one");
    let two = repository("two");
    let old = one.namespace(&base).with_guest("aphone").unwrap();
    let home = old.guest("aphone").unwrap().home.clone();
    std::fs::create_dir_all(&home).unwrap();
    let marker = home.join("notes.txt");
    std::fs::write(&marker, "kept").unwrap();

    let mut pointer = ActivePointer::new(Some(one.id().clone()));
    switch_repo(Some(&one), &two, false, false)
        .unwrap()
        .commit(&mut pointer)
        .unwrap();

    assert_eq!(pointer.active(), Some(two.id()));
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "kept");
    std::fs::remove_dir_all(&base).unwrap();
}
