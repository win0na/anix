// Fallback TUI shim for OMO Slim's Rex multiplexer.
//
// The opencode launcher sets REX_SESSION before Node starts; this plugin
// covers a launch that bypasses that launcher. Plugin load order can still
// race OMO's admission check, so the launcher is authoritative.

import { Plugin } from "@opencode/plugin/tui";
import { resolveRexSession } from "./core.js";

resolveRexSession();

export default Plugin.define({
  id: "rex-session-env",
  setup() {},
});
