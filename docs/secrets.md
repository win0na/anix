# Secrets and recovery

anix stores host secrets with sops and age. The Nix module sets the host key
path; the CLI manages recipients, rotation, and recovery.

## sops and age

- Host age key: `/var/lib/anix/secrets/age.key`, mode 0600.
- sops config: `/etc/anix/.sops.yaml`.
- Encrypted secrets: `/etc/anix/secrets/secrets.yaml`.
- `anix secrets init` creates the host age key, ensures its creation rule in
  `.sops.yaml`, and encrypts an empty secrets file. Valid encrypted secrets stay
  intact; bad key permissions are tightened.
- `anix secrets edit` opens the encrypted file with `sops --config .sops.yaml`
  instead of editing plaintext.
- `anix secrets add-host NAME` and `remove-host NAME` register or remove an age
  recipient, then run `sops updatekeys --yes`. `NAME` accepts an `age1...`
  recipient, `<name>.age.key` or `<name>.key` under `/var/lib/anix/secrets/`, or
  the current host name. Only that name falls back to
  `/var/lib/anix/secrets/age.key`; unknown names fail with the paths searched.
  Removing the local host recipient needs two confirmations; removing the last
  recipient fails.
- `anix secrets rotate` runs `sops updatekeys --yes` and `sops rotate --in-place`
  to rekey all values.
- `anix secrets doctor` checks paths, recipients, key permissions, encrypted
  file, recovery key, and tool availability.

The CLI structurally edits creation rules in `.sops.yaml`: inline `age:`, flow
lists, block sequences, block scalars, comments, and anchors. It refuses
unsupported forms without rewriting and restores `.sops.yaml` if `sops`
fails.

Commands accept `--dry-run` and `--yes` where they change files and need
`sops` or `age-keygen` on PATH. When `SOPS_AGE_KEY_FILE` is unset, `sops` runs
with it pointing at `/var/lib/anix/secrets/age.key`. Secret values stay out of
argv, logs, and JSON.

## Recovery key

`anix secrets recovery` generates a random 32-byte key, writes
`/var/lib/anix/secrets/recovery.key` (mode 0600), and prints it once.
`--recovery-out PATH` writes a 0600 copy. It refuses to overwrite or reprint an
existing key without `--force` (unless `--yes`); `--dry-run` shows the plan.

Keep the printed key offline. It is not a sops recipient yet; `.sops.yaml`
has host recipients only. The LUKS passphrase is separate; the planned
installer prints it once, can export a 0600 file, and never stores it in sops.

## Initrd recovery

The optional `recovery` feature wires initrd networking and Windows boot-health. The planned initrd unlock uses TPM2 plus a passphrase
fallback; on TPM2 failure it starts Wi-Fi and Tailscale SSH on port 4597 with
bounded retries.

- Credentials use an ephemeral SSH host key, authorized initrd keys, a Wi-Fi
  PSK from feature secrets, and a short-lived Tailscale auth key. Never reuse
  the host key.
- `anix secrets initrd init|rotate|remove|status` is scaffold and exits 2.
- Planned credentials go to `/boot/efi/anix/recovery.conf` on `ANIXESP` with
  root-only permissions. TPM2 sealing is used when available; on T2 hosts
  without usable TPM2, treat the file as plaintext exposure.
- Removal requires confirmation. A missing or rotated bundle falls back to the
  passphrase prompt.

## Offline recovery

Keep the recovery key, LUKS passphrase, and a copy of `/etc/anix` offline.
Test recovery on a spare host first.

## Next

[Bare metal](bare-metal.md) covers boot health and Windows coexistence.
[Troubleshooting](troubleshooting.md) covers decrypt and initrd failures.
