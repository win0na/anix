#!/usr/bin/env bats
# The fixture must not inherit the host's Herdr binary or socket: a test that
# ran `anix herdr` would otherwise link the fixture plugin into the real server.

setup() {
  load lib
  e2e_setup
}

@test "the fixture cannot reach the host Herdr" {
  [ -z "${HERDR_BIN_PATH:-}" ]
  [ -z "${HERDR_SOCKET_PATH:-}" ]
  [ -z "${HERDR_PANE_ID:-}" ]
  command -v herdr
  [ "$(command -v herdr)" = "$ANIX_E2E_STUBS/herdr" ]
}
