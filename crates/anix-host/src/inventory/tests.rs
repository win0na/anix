use std::fs;
use std::path::Path;

use super::*;

fn registry() -> Registry {
    Registry {
        roles: [
            "dev",
            "desktop",
            "wsl",
            "ios-userland",
            "tailscale-endpoint",
        ]
        .iter()
        .map(|role| role.to_string())
        .collect(),
        modules: ["base", "desktop", "dev", "ios-userland"]
            .iter()
            .map(|module| (module.to_string(), format!("modules/{module}")))
            .collect(),
    }
}

fn host(name: &str, class: Class, system: Option<&str>) -> Host {
    Host {
        name: name.to_string(),
        class,
        system: system.map(str::to_string),
        roles: vec!["dev".to_string()],
        tags: Vec::new(),
        modules: Vec::new(),
        secrets: Vec::new(),
        deploy: None,
    }
}

fn inventory(hosts: Vec<Host>) -> Inventory {
    Inventory {
        version: SCHEMA_VERSION,
        hosts,
    }
}

fn errors(inventory: &Inventory) -> Vec<InventoryError> {
    inventory.validate(&registry()).unwrap_err()
}

fn template(name: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join("templates/config/hosts").join(name))
        .unwrap_or_else(|error| panic!("cannot read the {name} template: {error}"))
}

#[test]
fn the_template_inventory_is_valid() {
    let inventory = parse(&template("inventory.toml")).unwrap();
    let registry = Registry::parse(&template("registry.toml")).unwrap();
    inventory.validate(&registry).unwrap();

    let names: Vec<&str> = inventory
        .hosts
        .iter()
        .map(|host| host.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "atemplate-nixos",
            "atemplate-wsl",
            "atemplate-darwin",
            "atemplate-ios",
            "atemplate-windows",
        ]
    );
    assert_eq!(inventory.hosts[0].class, Class::Nixos);
    assert_eq!(inventory.hosts[1].class, Class::NixosWsl);
    assert_eq!(inventory.hosts[2].class, Class::Darwin);
    assert_eq!(inventory.hosts[3].class, Class::Ios);
    assert_eq!(inventory.hosts[4].class, Class::Windows);
    assert_eq!(inventory.hosts[4].system, None);
    // Deploy is only on the classes that support it.
    assert!(inventory.hosts[0].deploy.is_some());
    assert!(inventory.hosts[3].deploy.is_none());
}

#[test]
fn the_template_round_trips_through_toml() {
    let inventory = parse(&template("inventory.toml")).unwrap();
    let text = toml::to_string(&inventory).unwrap();
    assert_eq!(parse(&text).unwrap(), inventory);
}

#[test]
fn the_inventory_is_json() {
    let inventory = parse(&template("inventory.toml")).unwrap();
    let json = inventory.to_json();
    assert_eq!(json["version"], serde_json::json!(1));
    assert_eq!(json["hosts"][0]["name"], "atemplate-nixos");
}

#[test]
fn an_invalid_name_fails() {
    let long = format!("a{}", "x".repeat(32));
    for name in [
        "Aphone", "phone", "1phone", "aphone-", "a-phone", "a", &long,
    ] {
        let errors = errors(&inventory(vec![host(
            name,
            Class::Nixos,
            Some("x86_64-linux"),
        )]));
        assert!(
            errors
                .iter()
                .any(|error| matches!(error, InventoryError::HostName { .. })),
            "{name} should be invalid: {errors:?}"
        );
    }
}

#[test]
fn anix_is_reserved() {
    let errors = errors(&inventory(vec![host(
        "anix",
        Class::Nixos,
        Some("x86_64-linux"),
    )]));
    assert_eq!(
        errors,
        [InventoryError::ReservedName {
            name: "anix".to_string()
        }]
    );
}

#[test]
fn duplicate_names_in_one_layer_fail() {
    let errors = errors(&inventory(vec![
        host("aphone", Class::Ios, Some("aarch64-linux")),
        host("aphone", Class::Ios, Some("aarch64-linux")),
    ]));
    assert_eq!(
        errors,
        [InventoryError::DuplicateHost {
            name: "aphone".to_string()
        }]
    );
}

fn ssh() -> Deploy {
    Deploy {
        transport: Some("ssh".to_string()),
        ..Deploy::default()
    }
}

#[test]
fn windows_must_not_set_a_system() {
    assert_eq!(
        errors(&inventory(vec![host(
            "awin",
            Class::Windows,
            Some("x86_64-linux")
        )])),
        [InventoryError::UnexpectedSystem {
            name: "awin".to_string(),
            class: Class::Windows,
        }]
    );
}

#[test]
fn windows_needs_no_system() {
    inventory(vec![host("awin", Class::Windows, None)])
        .validate(&registry())
        .unwrap();
}

#[test]
fn every_other_class_needs_a_system() {
    for class in [Class::Nixos, Class::NixosWsl, Class::Darwin, Class::Ios] {
        let errors = errors(&inventory(vec![host("ahost", class, None)]));
        assert_eq!(
            errors,
            [InventoryError::MissingSystem {
                name: "ahost".to_string(),
                class,
            }]
        );
    }
}

#[test]
fn an_unknown_class_is_a_parse_error() {
    let error = parse(
        "version = 1\n[[hosts]]\nname = \"aphone\"\nclass = \"plan9\"\n\
         system = \"x86_64-linux\"\nroles = []\n",
    )
    .unwrap_err();
    assert!(matches!(error, InventoryError::Parse { .. }));
    assert!(error.to_string().contains("unknown variant"), "{error}");
}

#[test]
fn unknown_roles_and_modules_fail() {
    let mut host = host("aphone", Class::Ios, Some("aarch64-linux"));
    host.roles = vec!["mystery".to_string()];
    host.modules = vec!["mystery".to_string()];
    assert_eq!(
        errors(&inventory(vec![host])),
        [
            InventoryError::UnknownRole {
                host: "aphone".to_string(),
                role: "mystery".to_string(),
            },
            InventoryError::UnknownModule {
                host: "aphone".to_string(),
                module: "mystery".to_string(),
            },
        ]
    );
}

#[test]
fn without_a_registry_roles_and_modules_are_not_checked() {
    let mut host = host("aphone", Class::Ios, Some("aarch64-linux"));
    host.roles = vec!["mystery".to_string()];
    host.modules = vec!["mystery".to_string()];
    inventory(vec![host]).validate_optional(None).unwrap();
}

#[test]
fn secrets_are_relative_yaml_paths_under_secrets() {
    for secret in ["secrets/aphone.yaml", "secrets/hosts/aphone.yaml"] {
        assert!(valid_secret_path(secret), "{secret} should be valid");
    }
    for secret in [
        "aphone.yaml",
        "secrets/aphone.yml",
        "secrets/aphone",
        "/secrets/aphone.yaml",
        "../secrets/aphone.yaml",
        "secrets/../aphone.yaml",
        "secrets/.yaml",
        "other/aphone.yaml",
    ] {
        assert!(!valid_secret_path(secret), "{secret} should be invalid");
    }

    let mut host = host("aphone", Class::Ios, Some("aarch64-linux"));
    host.secrets = vec!["aphone.yaml".to_string()];
    assert_eq!(
        errors(&inventory(vec![host])),
        [InventoryError::InvalidSecret {
            host: "aphone".to_string(),
            secret: "aphone.yaml".to_string(),
        }]
    );
}

#[test]
fn the_version_must_be_one() {
    let errors = Inventory {
        version: 2,
        hosts: Vec::new(),
    }
    .validate(&registry())
    .unwrap_err();
    assert_eq!(errors, [InventoryError::Version { found: 2 }]);
}

#[test]
fn deploy_is_only_for_nixos_and_darwin() {
    let mut ios = host("aphone", Class::Ios, Some("aarch64-linux"));
    ios.deploy = Some(ssh());
    assert_eq!(
        errors(&inventory(vec![ios])),
        [InventoryError::DeployUnsupported {
            host: "aphone".to_string(),
            class: Class::Ios,
        }]
    );

    let mut windows = host("awin", Class::Windows, None);
    windows.deploy = Some(ssh());
    assert_eq!(
        errors(&inventory(vec![windows])),
        [InventoryError::DeployUnsupported {
            host: "awin".to_string(),
            class: Class::Windows,
        }]
    );

    for class in [Class::Nixos, Class::NixosWsl, Class::Darwin] {
        let mut host = host("ahost", class, Some("x86_64-linux"));
        host.deploy = Some(ssh());
        inventory(vec![host]).validate(&registry()).unwrap();
    }
}

#[test]
fn unknown_fields_are_rejected() {
    let error = parse(
        "version = 1\n[[hosts]]\nname = \"aphone\"\nclass = \"ios\"\n\
         system = \"aarch64-linux\"\nroles = []\nextra = true\n",
    )
    .unwrap_err();
    assert!(matches!(error, InventoryError::Parse { .. }));
}

#[test]
fn roles_are_required() {
    let error = parse(
        "version = 1\n[[hosts]]\nname = \"aphone\"\nclass = \"ios\"\n\
         system = \"aarch64-linux\"\n",
    )
    .unwrap_err();
    assert!(error.to_string().contains("roles"), "{error}");
}

#[test]
fn merge_prefers_the_higher_layer() {
    let mut lower_host = host("awsl", Class::NixosWsl, Some("x86_64-linux"));
    lower_host.roles = vec!["dev".to_string(), "wsl".to_string()];
    lower_host.tags = vec!["personal".to_string()];
    lower_host.modules = vec!["base".to_string(), "dev".to_string()];
    lower_host.secrets = vec!["secrets/awsl.yaml".to_string()];
    lower_host.deploy = Some(Deploy {
        transport: Some("ssh".to_string()),
        port: Some(4597),
        user: Some("anix".to_string()),
        host_key: None,
        public_host_key: None,
    });

    let mut higher_host = host("awsl", Class::Nixos, Some("aarch64-linux"));
    higher_host.roles = vec!["desktop".to_string()];
    higher_host.tags = Vec::new();
    higher_host.modules = vec!["desktop".to_string()];
    higher_host.secrets = Vec::new();
    higher_host.deploy = Some(Deploy {
        transport: None,
        port: Some(2222),
        user: None,
        host_key: Some("SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU".to_string()),
        public_host_key: Some("AAAAB3Nza".to_string()),
    });

    let merged = merge(&[inventory(vec![lower_host]), inventory(vec![higher_host])]);
    assert_eq!(merged.hosts.len(), 1);
    let awsl = &merged.hosts[0];
    // Scalar fields take the higher value.
    assert_eq!(awsl.class, Class::Nixos);
    assert_eq!(awsl.system.as_deref(), Some("aarch64-linux"));
    // Lists replace wholesale, even with an empty list.
    assert_eq!(awsl.roles, vec!["desktop".to_string()]);
    assert!(awsl.tags.is_empty());
    assert_eq!(awsl.modules, vec!["desktop".to_string()]);
    assert!(awsl.secrets.is_empty());
    // Nested tables merge field by field.
    let deploy = awsl.deploy.as_ref().unwrap();
    assert_eq!(deploy.transport.as_deref(), Some("ssh"));
    assert_eq!(deploy.port, Some(2222));
    assert_eq!(deploy.user.as_deref(), Some("anix"));
    assert_eq!(
        deploy.host_key.as_deref(),
        Some("SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU")
    );
    assert_eq!(deploy.public_host_key.as_deref(), Some("AAAAB3Nza"));
}

#[test]
fn merge_appends_later_hosts_and_keeps_order() {
    let merged = merge(&[
        inventory(vec![host("aphone", Class::Ios, Some("aarch64-linux"))]),
        inventory(vec![
            host("awsl", Class::NixosWsl, Some("x86_64-linux")),
            host("aphone", Class::Ios, Some("aarch64-linux")),
        ]),
    ]);
    let names: Vec<&str> = merged.hosts.iter().map(|host| host.name.as_str()).collect();
    assert_eq!(names, ["aphone", "awsl"]);
}

#[test]
fn merge_validated_rejects_a_duplicate_inside_one_layer() {
    let layer = inventory(vec![
        host("aphone", Class::Ios, Some("aarch64-linux")),
        host("aphone", Class::Ios, Some("aarch64-linux")),
    ]);
    let errors = merge_validated(&[layer], Some(&registry())).unwrap_err();
    assert!(errors
        .iter()
        .any(|error| matches!(error, InventoryError::DuplicateHost { .. })));
}

#[test]
fn merge_validated_accepts_the_merged_layers() {
    let mut local = host("aphone", Class::Ios, Some("aarch64-linux"));
    local.tags = vec!["local".to_string()];
    let merged = merge_validated(
        &[
            inventory(vec![host("aphone", Class::Ios, Some("aarch64-linux"))]),
            inventory(vec![local]),
        ],
        Some(&registry()),
    )
    .unwrap();
    assert_eq!(merged.hosts[0].tags, vec!["local".to_string()]);
}

#[test]
fn a_deploy_table_needs_the_ssh_transport() {
    let mut no_transport = host("ahost", Class::Nixos, Some("x86_64-linux"));
    no_transport.deploy = Some(Deploy::default());
    assert_eq!(
        errors(&inventory(vec![no_transport])),
        [InventoryError::MissingTransport {
            host: "ahost".to_string()
        }]
    );

    let mut bad_transport = host("ahost", Class::Nixos, Some("x86_64-linux"));
    bad_transport.deploy = Some(Deploy {
        transport: Some("telnet".to_string()),
        ..Deploy::default()
    });
    assert_eq!(
        errors(&inventory(vec![bad_transport])),
        [InventoryError::InvalidTransport {
            host: "ahost".to_string(),
            transport: "telnet".to_string(),
        }]
    );
}

#[test]
fn a_pinned_host_key_is_a_sha256_fingerprint() {
    for bad in ["pinned", "MD5:abc", "SHA256:", "SHA256:short"] {
        let mut entry = host("ahost", Class::Nixos, Some("x86_64-linux"));
        entry.deploy = Some(Deploy {
            host_key: Some(bad.to_string()),
            ..ssh()
        });
        assert!(
            errors(&inventory(vec![entry])).contains(&InventoryError::InvalidHostKey {
                host: "ahost".to_string(),
                key: bad.to_string(),
            }),
            "{bad} was accepted"
        );
    }

    let mut entry = host("ahost", Class::Nixos, Some("x86_64-linux"));
    entry.deploy = Some(Deploy {
        host_key: Some("SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU".to_string()),
        ..ssh()
    });
    inventory(vec![entry]).validate(&registry()).unwrap();
}
