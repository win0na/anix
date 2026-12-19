# Bootstrap resources

The app embeds two build outputs here: `bootstrap.tar.gz`, the sealed userland
archive, and `manifest.json`, which pins the archive SHA-256, schema version,
version and file list. Neither file is committed; `.gitignore` keeps them out.

Build them from the `anix-bootstrap` package and copy the result:

```sh
nix build .#anix-bootstrap
cp result/bootstrap.tar.gz result/manifest.json apps/ios/Resources/Bootstrap/
```

`nix build .#anix-bootstrap` builds for the current system. The iOS guest is
aarch64 Linux, so its archive needs an emulated or cross aarch64-linux builder
when the host is not aarch64 Linux. The real device archive is built in the
release job.

`BootstrapResources` in `AnixShell` loads both files from the app bundle. It
parses the manifest fields and checks the archive SHA-256 with CryptoKit before
anything installs the archive. A missing, malformed or mismatched resource
throws a typed `BootstrapResourceError`.

The manifest schema is 1 and matches `crates/anix-host/src/bootstrap/mod.rs`.
The simulator CI job stages these files and records the manifest hash before it
generates the Xcode project.
