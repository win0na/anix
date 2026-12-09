#!/usr/bin/env bats

setup() {
  load lib
  bin=$BATS_TEST_TMPDIR/bin
  mkdir -p "$bin"

  cat >"$bin/herdr" <<'SH'
#!/usr/bin/env bash
if [[ ${1:-} == pane && ${2:-} == list ]]; then
  printf '%s\n' '{"result":{"panes":[{"pane_id":"pane-1","focused":true,"workspace_id":"ws-1","tab_id":"tab-1","cwd":"/tmp"}]}}'
  exit 0
fi
if [[ ${1:-} == pane && ${2:-} == split ]]; then
  printf '%s\n' "$*" >>"$HERDR_TEST_ARGS"
  printf '%s\n' '{"result":{"pane":{"pane_id":"pane-2"}}}'
  exit 0
fi
printf '%s\n' "$*" >>"$HERDR_TEST_ARGS"
SH
  cat >"$bin/ttt" <<'SH'
#!/usr/bin/env bash
exit 0
SH
  chmod +x "$bin/herdr" "$bin/ttt"

  export HERDR_BIN_PATH=$bin/herdr
  export HERDR_TEST_ARGS=$BATS_TEST_TMPDIR/args
  : >"$HERDR_TEST_ARGS"
  unset HERDR_PANE_ID HERDR_SOCKET_PATH
  export PATH="$bin:$PATH"
}

@test "bar opens the bar entrypoint as an overlay" {
  run "$ANIX_CLI" herdr action bar
  [ "$status" -eq 0 ]
  [ "$(cat "$HERDR_TEST_ARGS")" = \
    "plugin pane open --plugin herdr-bar --entrypoint bar --placement overlay" ]
}

@test "sidebar focuses the explorer" {
  run "$ANIX_CLI" herdr action sidebar
  [ "$status" -eq 0 ]
  [ "$(cat "$HERDR_TEST_ARGS")" = "plugin action invoke herdr-sidebar.show-explorer" ]
}

@test "ttt opens a split below the focused pane" {
  run "$ANIX_CLI" herdr action ttt
  [ "$status" -eq 0 ]
  grep -q '^pane split pane-1 --direction down --ratio 0.65' "$HERDR_TEST_ARGS"
  grep -q '^pane run pane-2 ttt$' "$HERDR_TEST_ARGS"
  grep -q '^pane report-metadata pane-2 --source herdr-sidebar-ttt' "$HERDR_TEST_ARGS"
}

@test "ide splits the focused pane and starts ttt" {
  run "$ANIX_CLI" herdr ide
  [ "$status" -eq 0 ]
  grep -q '^pane split pane-1 --direction down --ratio 0.65' "$HERDR_TEST_ARGS"
  grep -q '^pane run pane-2 ttt$' "$HERDR_TEST_ARGS"
  grep -q '^pane report-metadata pane-2 --source herdr-sidebar-ttt' "$HERDR_TEST_ARGS"
}

@test "an unknown action is a usage error" {
  run "$ANIX_CLI" herdr action nope
  [ "$status" -eq 2 ]
  [[ $output == *"invalid value"* ]]
}
