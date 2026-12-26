# Rust libraries

CI copies the Cargo static libraries here before generating the Xcode
project: `libanix_ios.a` from `cargo build --target aarch64-apple-ios-sim`
for simulator runs and `aarch64-apple-ios` for device archives. The libraries
are build output and stay out of git; this file keeps the directory.

`project.yml` references `libanix_ios.a` as an optional source, so project
generation works before the first Rust build.
