import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import { Plugin } from "@opencode/plugin/tui";
import { createScrollbarSync, scrollbarVisibleFromConfig } from "./core.js";

function configText() {
  const base =
    process.env.XDG_CONFIG_HOME ||
    join(process.env.HOME || homedir(), ".config");
  try {
    return readFileSync(join(base, "opencode/cli.json"), "utf8");
  } catch {
    return "";
  }
}

function hasScrollbarCommand(context) {
  try {
    return context.keymap
      .commands()
      .some((command) => command.id === "session.toggle.scrollbar");
  } catch {
    return false;
  }
}

// cli.json keeps the persisted setting. This plugin hides the scrollbar in a
// narrow or portrait terminal and restores it when the terminal becomes wide.
export default Plugin.define({
  id: "scrollbar-orientation",
  setup(context) {
    const readSize = () => [
      process.stdout.columns || context.renderer.width,
      process.stdout.rows || context.renderer.height,
    ];
    return createScrollbarSync({
      readSize,
      initialHidden: !scrollbarVisibleFromConfig(configText()),
      // The session command is registered after the first tick. Dispatching
      // during setup silently does nothing, so wait until it appears.
      canDispatch: () => hasScrollbarCommand(context),
      dispatch: () => context.keymap.dispatch("session.toggle.scrollbar"),
      subscribe: (callback) => {
        process.stdout.on("resize", callback);
        return () => process.stdout.off("resize", callback);
      },
    });
  },
});
