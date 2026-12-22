# anix config repository

This repository holds the hosts, Nix modules, and secrets for one anix setup.
It starts from the template that ships with the anix app, and it pins the app as
a flake input.

## First run

1. Rename the `atemplate-*` examples in `hosts/inventory.toml` to your own
   hosts. Each entry is self-contained and carries its class, system, roles,
   modules, and optional deploy settings.
2. Add a module name to `hosts/registry.toml` before a host uses it. The
   registry maps the name to its path under `modules/`.
3. Edit the module files for your machine. `modules/base.nix` is shared by
   NixOS and nix-darwin hosts.
4. Run `./scripts/check.sh`.

`nix run .#anix -- <command>` runs the pinned CLI from this checkout.

## Secrets

Secrets are sops files at `secrets/<host>.yaml`. Copy `.sops.yaml.example` to
`.sops.yaml` and replace the placeholder age recipients with your own:

```sh
cp .sops.yaml.example .sops.yaml
```

After a host has a key, add its file to that host's entry:

```toml
secrets = ["secrets/myhost.yaml"]
```

Never commit a private key. `secrets/` holds encrypted files only, and `local/`
is gitignored for machine overrides.

## Check

`./scripts/check.sh` evaluates every host configuration without building a
kernel, validates the inventory with the pinned CLI, and requires a flake
output for every non-windows host.

## License

GPL-3.0-or-later. See `LICENSE`.
