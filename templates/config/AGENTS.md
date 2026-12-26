# Agent notes

This is an anix config repository, created from the template that ships with
the anix app.

- `hosts/inventory.toml` is the host manifest. Every entry is self-contained.
  `hosts/registry.toml` lists the roles and modules an entry may reference.
- Add a module to the registry before a host uses it. The registry path is
  relative to this repository (`modules/<name>`).
- `local/` is gitignored and holds machine overrides. Never commit it.
- `secrets/` holds encrypted sops files. Never commit a private key or a
  decrypted secret.
- `./scripts/check.sh` is the gate. Run it before you commit.
- The `anix` flake input is the app. Do not add app source to this repository.
